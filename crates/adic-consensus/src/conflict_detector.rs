//! Conflict Detection Module
//!
//! Per ADIC Yellow Paper Section 4.2 (Conflict Resolution):
//! Detects conflicts BEFORE message creation and assigns deterministic ConflictIds.
//!
//! This module activates the conflict tracking infrastructure that was previously
//! dormant (ConflictId defaulted to none() in all production paths).
//!
//! Conflict types detected:
//! - Double-spend: Same sender would exceed balance if both transfers finalize
//! - Parent conflict: Inheriting conflict from a parent message
//! - State inconsistency: Parents reference incompatible state

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use adic_storage::StorageEngine;
use adic_types::{ConflictId, MessageId, PublicKey};
use sha2::{Digest, Sha256};
use tokio::sync::RwLock;
use tracing::{debug, warn};

/// Types of conflicts that can be detected
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConflictType {
    /// Double-spend: conflicting value transfers from same sender
    DoubleSpend = 1,
    /// State inconsistency: parents reference incompatible state
    StateInconsistency = 2,
    /// Inherited conflict from parent message
    ParentConflict = 3,
}

impl ConflictType {
    /// Get the prefix byte for conflict ID generation
    pub fn prefix(&self) -> u8 {
        *self as u8
    }
}

/// Tracks pending transfers for double-spend detection
#[derive(Debug, Clone)]
pub struct PendingTransfer {
    pub message_id: MessageId,
    pub amount: u64,
    pub timestamp: i64,
}

/// Conflict detector for proactive conflict identification
///
/// This detector is called BEFORE message creation to:
/// 1. Check if a new transfer would conflict with pending ones
/// 2. Check if parents have unresolved conflicts (inheritance)
/// 3. Generate deterministic ConflictIds when conflicts are detected
pub struct ConflictDetector {
    /// Pending transfers by sender address (for double-spend detection)
    pending_transfers: Arc<RwLock<HashMap<PublicKey, Vec<PendingTransfer>>>>,
    /// Known conflict IDs and their participating messages
    known_conflicts: Arc<RwLock<HashMap<ConflictId, HashSet<MessageId>>>>,
    /// Message to conflict mapping (for quick lookup)
    message_conflicts: Arc<RwLock<HashMap<MessageId, ConflictId>>>,
}

impl ConflictDetector {
    /// Create a new conflict detector
    pub fn new() -> Self {
        Self {
            pending_transfers: Arc::new(RwLock::new(HashMap::new())),
            known_conflicts: Arc::new(RwLock::new(HashMap::new())),
            message_conflicts: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Detect conflicts before message creation
    ///
    /// This is the main entry point called during message creation flow.
    /// Returns Some(ConflictId) if a conflict is detected, None otherwise.
    pub async fn detect_conflicts(
        &self,
        proposer: &PublicKey,
        parents: &[MessageId],
        transfer_amount: Option<u64>,
        available_balance: u64,
        storage: &StorageEngine,
    ) -> Option<ConflictId> {
        // 1. Check for double-spend conflicts
        if let Some(amount) = transfer_amount {
            if let Some(conflict) = self
                .check_double_spend(proposer, amount, available_balance)
                .await
            {
                return Some(conflict);
            }
        }

        // 2. Check for inherited parent conflicts
        if let Some(conflict) = self.check_parent_conflicts(parents).await {
            return Some(conflict);
        }

        // 3. Check for state inconsistency between parents
        if parents.len() > 1 {
            if let Some(conflict) = self.check_state_inconsistency(parents, storage).await {
                return Some(conflict);
            }
        }

        None
    }

    /// Check for double-spend conflict
    ///
    /// A double-spend occurs when pending transfers from the same sender
    /// would exceed the available balance if all finalized.
    async fn check_double_spend(
        &self,
        sender: &PublicKey,
        new_amount: u64,
        available_balance: u64,
    ) -> Option<ConflictId> {
        let pending = self.pending_transfers.read().await;
        if let Some(transfers) = pending.get(sender) {
            let pending_total: u64 = transfers.iter().map(|t| t.amount).sum();

            if pending_total + new_amount > available_balance {
                // Double-spend detected!
                let participants: Vec<MessageId> = transfers.iter().map(|t| t.message_id).collect();

                debug!(
                    sender = %hex::encode(sender.as_bytes()),
                    pending_total = pending_total,
                    new_amount = new_amount,
                    available = available_balance,
                    "Double-spend conflict detected"
                );

                return Some(Self::generate_conflict_id(
                    ConflictType::DoubleSpend,
                    &participants,
                ));
            }
        }
        None
    }

    /// Check for conflicts inherited from parents
    async fn check_parent_conflicts(&self, parents: &[MessageId]) -> Option<ConflictId> {
        let message_conflicts = self.message_conflicts.read().await;

        for parent in parents {
            if let Some(conflict_id) = message_conflicts.get(parent) {
                if !conflict_id.is_none() {
                    debug!(
                        parent = %parent,
                        conflict = %conflict_id.0,
                        "Inheriting conflict from parent"
                    );
                    return Some(conflict_id.clone());
                }
            }
        }
        None
    }

    /// Check for state inconsistency between parents
    ///
    /// Parents are inconsistent if they reference conflicting state
    /// (e.g., different outcomes of the same conflict)
    async fn check_state_inconsistency(
        &self,
        parents: &[MessageId],
        _storage: &StorageEngine,
    ) -> Option<ConflictId> {
        // Get conflicts associated with each parent
        let message_conflicts = self.message_conflicts.read().await;
        let known_conflicts = self.known_conflicts.read().await;

        let mut parent_conflicts: HashMap<&ConflictId, Vec<MessageId>> = HashMap::new();

        for parent in parents {
            if let Some(conflict_id) = message_conflicts.get(parent) {
                if !conflict_id.is_none() {
                    parent_conflicts
                        .entry(conflict_id)
                        .or_default()
                        .push(*parent);
                }
            }
        }

        // Check if any conflict has multiple parents on different sides
        for (conflict_id, parent_list) in parent_conflicts {
            if parent_list.len() > 1 {
                if let Some(participants) = known_conflicts.get(conflict_id) {
                    // Check if parents are on different sides of the conflict
                    // (simplified: if both are in the conflict, it's inconsistent)
                    let count = parent_list
                        .iter()
                        .filter(|p| participants.contains(p))
                        .count();
                    if count > 1 {
                        warn!(
                            conflict = %conflict_id.0,
                            parents = ?parent_list,
                            "State inconsistency: parents on different conflict sides"
                        );
                        return Some(Self::generate_conflict_id(
                            ConflictType::StateInconsistency,
                            &parent_list,
                        ));
                    }
                }
            }
        }

        None
    }

    /// Generate a deterministic conflict ID from conflict type and participants
    ///
    /// The ID is a hash of the conflict type and sorted participant message IDs,
    /// ensuring the same conflict always gets the same ID regardless of discovery order.
    pub fn generate_conflict_id(
        conflict_type: ConflictType,
        participants: &[MessageId],
    ) -> ConflictId {
        let mut hasher = Sha256::new();

        // Add conflict type prefix
        hasher.update([conflict_type.prefix()]);

        // Sort participants for determinism
        let mut sorted_participants = participants.to_vec();
        sorted_participants.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));

        // Hash each participant
        for participant in &sorted_participants {
            hasher.update(participant.as_bytes());
        }

        let hash = hasher.finalize();
        let id = format!("{:x}", hash);

        ConflictId::new(id)
    }

    /// Register a pending transfer for double-spend tracking
    pub async fn register_pending_transfer(
        &self,
        sender: &PublicKey,
        message_id: MessageId,
        amount: u64,
    ) {
        let mut pending = self.pending_transfers.write().await;
        pending.entry(*sender).or_default().push(PendingTransfer {
            message_id,
            amount,
            timestamp: chrono::Utc::now().timestamp(),
        });
    }

    /// Mark a transfer as finalized (remove from pending)
    pub async fn finalize_transfer(&self, sender: &PublicKey, message_id: &MessageId) {
        let mut pending = self.pending_transfers.write().await;
        if let Some(transfers) = pending.get_mut(sender) {
            transfers.retain(|t| t.message_id != *message_id);
            if transfers.is_empty() {
                pending.remove(sender);
            }
        }
    }

    /// Register a conflict and its participants
    pub async fn register_conflict(&self, conflict_id: ConflictId, participants: Vec<MessageId>) {
        if conflict_id.is_none() {
            return;
        }

        let mut known = self.known_conflicts.write().await;
        let mut msg_conflicts = self.message_conflicts.write().await;

        // Register participants
        let entry = known.entry(conflict_id.clone()).or_default();
        for participant in &participants {
            entry.insert(*participant);
            msg_conflicts.insert(*participant, conflict_id.clone());
        }
    }

    /// Add a message to an existing conflict
    pub async fn add_to_conflict(&self, conflict_id: &ConflictId, message_id: MessageId) {
        if conflict_id.is_none() {
            return;
        }

        let mut known = self.known_conflicts.write().await;
        let mut msg_conflicts = self.message_conflicts.write().await;

        if let Some(participants) = known.get_mut(conflict_id) {
            participants.insert(message_id);
        } else {
            let mut set = HashSet::new();
            set.insert(message_id);
            known.insert(conflict_id.clone(), set);
        }
        msg_conflicts.insert(message_id, conflict_id.clone());
    }

    /// Get the conflict ID for a message, if any
    pub async fn get_message_conflict(&self, message_id: &MessageId) -> Option<ConflictId> {
        let msg_conflicts = self.message_conflicts.read().await;
        msg_conflicts.get(message_id).cloned()
    }

    /// Check if a conflict exists
    pub async fn has_conflict(&self, conflict_id: &ConflictId) -> bool {
        let known = self.known_conflicts.read().await;
        known.contains_key(conflict_id)
    }

    /// Get all participants in a conflict
    pub async fn get_conflict_participants(&self, conflict_id: &ConflictId) -> Vec<MessageId> {
        let known = self.known_conflicts.read().await;
        known
            .get(conflict_id)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default()
    }

    /// Clean up old pending transfers (older than max_age_seconds)
    pub async fn cleanup_old_transfers(&self, max_age_seconds: i64) {
        let now = chrono::Utc::now().timestamp();
        let mut pending = self.pending_transfers.write().await;

        for transfers in pending.values_mut() {
            transfers.retain(|t| now - t.timestamp < max_age_seconds);
        }

        // Remove empty entries
        pending.retain(|_, v| !v.is_empty());
    }

    /// Get statistics about tracked conflicts
    pub async fn get_stats(&self) -> ConflictDetectorStats {
        let pending = self.pending_transfers.read().await;
        let known = self.known_conflicts.read().await;

        ConflictDetectorStats {
            pending_senders: pending.len(),
            pending_transfers: pending.values().map(|v| v.len()).sum(),
            known_conflicts: known.len(),
            conflicting_messages: known.values().map(|v| v.len()).sum(),
        }
    }
}

impl Default for ConflictDetector {
    fn default() -> Self {
        Self::new()
    }
}

/// Statistics about conflict detection state
#[derive(Debug, Clone)]
pub struct ConflictDetectorStats {
    pub pending_senders: usize,
    pub pending_transfers: usize,
    pub known_conflicts: usize,
    pub conflicting_messages: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_conflict_id_generation_determinism() {
        let msg1 = MessageId::new(b"msg1");
        let msg2 = MessageId::new(b"msg2");

        // Same participants in different order should produce same ID
        let id1 = ConflictDetector::generate_conflict_id(ConflictType::DoubleSpend, &[msg1, msg2]);
        let id2 = ConflictDetector::generate_conflict_id(ConflictType::DoubleSpend, &[msg2, msg1]);

        assert_eq!(id1, id2);
    }

    #[tokio::test]
    async fn test_different_conflict_types_produce_different_ids() {
        let msg1 = MessageId::new(b"msg1");
        let msg2 = MessageId::new(b"msg2");

        let ds_id =
            ConflictDetector::generate_conflict_id(ConflictType::DoubleSpend, &[msg1, msg2]);
        let si_id =
            ConflictDetector::generate_conflict_id(ConflictType::StateInconsistency, &[msg1, msg2]);

        assert_ne!(ds_id, si_id);
    }

    #[tokio::test]
    async fn test_double_spend_detection() {
        let detector = ConflictDetector::new();
        let sender = PublicKey::from_bytes([1; 32]);
        let msg1 = MessageId::new(b"transfer1");

        // Register a pending transfer of 100 units
        detector.register_pending_transfer(&sender, msg1, 100).await;

        // Try to make another transfer that would exceed balance
        let conflict = detector.check_double_spend(&sender, 50, 120).await;

        // 100 + 50 > 120, should detect double-spend
        assert!(conflict.is_some());
    }

    #[tokio::test]
    async fn test_no_double_spend_within_balance() {
        let detector = ConflictDetector::new();
        let sender = PublicKey::from_bytes([1; 32]);
        let msg1 = MessageId::new(b"transfer1");

        // Register a pending transfer of 50 units
        detector.register_pending_transfer(&sender, msg1, 50).await;

        // Try to make another transfer within balance
        let conflict = detector.check_double_spend(&sender, 30, 100).await;

        // 50 + 30 <= 100, no conflict
        assert!(conflict.is_none());
    }

    #[tokio::test]
    async fn test_parent_conflict_inheritance() {
        let detector = ConflictDetector::new();
        let parent = MessageId::new(b"parent");
        let conflict_id = ConflictId::new("test-conflict".to_string());

        // Register parent with conflict
        detector
            .register_conflict(conflict_id.clone(), vec![parent])
            .await;

        // Check that child would inherit conflict
        let inherited = detector.check_parent_conflicts(&[parent]).await;
        assert_eq!(inherited, Some(conflict_id));
    }

    #[tokio::test]
    async fn test_finalize_transfer_cleanup() {
        let detector = ConflictDetector::new();
        let sender = PublicKey::from_bytes([1; 32]);
        let msg1 = MessageId::new(b"transfer1");
        let msg2 = MessageId::new(b"transfer2");

        detector.register_pending_transfer(&sender, msg1, 50).await;
        detector.register_pending_transfer(&sender, msg2, 30).await;

        // Finalize first transfer
        detector.finalize_transfer(&sender, &msg1).await;

        // Check remaining pending
        let stats = detector.get_stats().await;
        assert_eq!(stats.pending_transfers, 1);
    }

    #[tokio::test]
    async fn test_conflict_stats() {
        let detector = ConflictDetector::new();
        let sender = PublicKey::from_bytes([1; 32]);
        let msg1 = MessageId::new(b"msg1");
        let msg2 = MessageId::new(b"msg2");
        let conflict_id = ConflictId::new("conflict1".to_string());

        detector.register_pending_transfer(&sender, msg1, 100).await;
        detector
            .register_conflict(conflict_id, vec![msg1, msg2])
            .await;

        let stats = detector.get_stats().await;
        assert_eq!(stats.pending_senders, 1);
        assert_eq!(stats.pending_transfers, 1);
        assert_eq!(stats.known_conflicts, 1);
        assert_eq!(stats.conflicting_messages, 2);
    }
}
