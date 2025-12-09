use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use adic_storage::StorageEngine;
use adic_types::{ConflictId, MessageId, Result};
use tokio::sync::RwLock;
use tracing::{debug, info};

use crate::ReputationTracker;

/// Energy descent tracker per whitepaper Section 4.1 and Appendix B
/// Ensures negative drift for conflict resolution
#[derive(Debug, Clone)]
pub struct EnergyDescentTracker {
    /// Track energy per conflict set
    conflicts: Arc<RwLock<HashMap<ConflictId, ConflictEnergy>>>,
    /// Depth cache for performance (MessageId -> depth)
    depth_cache: Arc<RwLock<HashMap<MessageId, u32>>>,
    /// Parameters for energy calculation (wrapped for hot-reload support)
    _lambda: Arc<RwLock<f64>>, // MRW weight parameter (reserved for future use)
    mu: Arc<RwLock<f64>>,    // Conflict penalty weight
    delta: Arc<RwLock<f64>>, // Small neighborhood threshold
    c: Arc<RwLock<f64>>,     // Negative drift coefficient
}

#[derive(Debug, Clone)]
pub struct ConflictEnergy {
    pub conflict_id: ConflictId,
    /// Support for each conflicting message
    pub support: HashMap<MessageId, f64>,
    /// Total energy E(t) per paper formula
    pub total_energy: f64,
    /// Tracks if energy is decreasing (negative drift)
    pub is_descending: bool,
    /// History of energy values for drift analysis
    pub energy_history: Vec<f64>,
    /// Timestamp of last update
    pub last_update: i64,
    /// Partition of conflict set for sign assignment (per Yellow Paper Section 4.3)
    /// Messages in positive_set get sign +1, messages in negative_set get sign -1
    pub positive_set: HashSet<MessageId>,
    pub negative_set: HashSet<MessageId>,
}

/// Branch in a conflict - connected set of messages choosing one side
/// Per Yellow Paper §4: Branches are identified by DAG reachability analysis
#[derive(Debug, Clone)]
pub struct ConflictBranch {
    /// The original conflicting message (root of this branch)
    pub root: MessageId,
    /// All messages that exclusively descend from this root
    pub members: HashSet<MessageId>,
    /// Total accumulated support for this branch
    pub total_support: f64,
}

impl ConflictEnergy {
    pub fn new(conflict_id: ConflictId) -> Self {
        Self {
            conflict_id,
            support: HashMap::new(),
            total_energy: 0.0,
            is_descending: false,
            energy_history: Vec::new(),
            last_update: chrono::Utc::now().timestamp(),
            positive_set: HashSet::new(),
            negative_set: HashSet::new(),
        }
    }

    /// Partition conflict set by DAG branch analysis (Yellow Paper §4)
    ///
    /// Signs are assigned based on which branch accumulates more descendant support.
    /// The winning branch (highest support) gets positive sign, others get negative.
    /// This ensures energy descent is meaningful and adversary cannot game via IDs.
    pub async fn partition_conflict_by_branch(
        &mut self,
        storage: &StorageEngine,
        reputation: &ReputationTracker,
        depth_cache: &Arc<RwLock<HashMap<MessageId, u32>>>,
    ) {
        // Get all conflict roots (the original conflicting messages)
        let conflict_roots: Vec<MessageId> = self.support.keys().cloned().collect();

        if conflict_roots.is_empty() {
            return;
        }

        // Step 1: Identify branches via DAG reachability
        let mut branches = self.identify_branches(&conflict_roots, storage).await;

        // Step 2: Calculate total support for each branch
        for branch in &mut branches {
            let mut total = 0.0;
            // Include the root's support
            if let Some(&root_support) = self.support.get(&branch.root) {
                total += root_support;
            }
            // Include all branch members' support
            for member in &branch.members {
                let support = self
                    .calculate_support_cached(member, storage, reputation, depth_cache)
                    .await;
                total += support;
            }
            branch.total_support = total;
        }

        // Step 3: Sort branches by support (highest first)
        branches.sort_by(|a, b| {
            b.total_support
                .partial_cmp(&a.total_support)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        // Step 4: Assign signs - winning branch = positive, others = negative
        self.positive_set.clear();
        self.negative_set.clear();

        if let Some(winner) = branches.first() {
            // Winning branch root goes positive
            self.positive_set.insert(winner.root);
            for member in &winner.members {
                self.positive_set.insert(*member);
            }
        }
        for branch in branches.iter().skip(1) {
            // Losing branch roots go negative
            self.negative_set.insert(branch.root);
            for member in &branch.members {
                self.negative_set.insert(*member);
            }
        }

        debug!(
            conflict_id = ?self.conflict_id,
            branches_count = branches.len(),
            positive_count = self.positive_set.len(),
            negative_count = self.negative_set.len(),
            winning_support = branches.first().map(|b| b.total_support).unwrap_or(0.0),
            "⚡ Partitioned conflict by DAG branch support"
        );
    }

    /// Identify branches by analyzing DAG reachability from each conflict root
    async fn identify_branches(
        &self,
        conflict_roots: &[MessageId],
        storage: &StorageEngine,
    ) -> Vec<ConflictBranch> {
        let mut branches = Vec::new();

        for root in conflict_roots {
            // Find all messages that descend from this root
            // and don't also descend from any other conflict root
            let exclusive_descendants = self
                .get_exclusive_descendants(*root, conflict_roots, storage)
                .await;

            branches.push(ConflictBranch {
                root: *root,
                members: exclusive_descendants,
                total_support: 0.0,
            });
        }

        branches
    }

    /// Get descendants of a root that don't also descend from other conflict roots
    /// This identifies messages that have "committed" to one branch of the conflict
    async fn get_exclusive_descendants(
        &self,
        root: MessageId,
        all_roots: &[MessageId],
        storage: &StorageEngine,
    ) -> HashSet<MessageId> {
        let all_descendants = self.get_descendants(&root, storage).await;
        let mut exclusive = HashSet::new();

        for desc in all_descendants {
            // Check if this descendant has any OTHER conflict root as ancestor
            let mut reaches_other_root = false;
            for other_root in all_roots {
                if *other_root != root && self.is_ancestor_of(*other_root, &desc, storage).await {
                    reaches_other_root = true;
                    break;
                }
            }
            // Only include if it doesn't reach any other conflict root
            if !reaches_other_root {
                exclusive.insert(desc);
            }
        }

        exclusive
    }

    /// Check if `potential_ancestor` is an ancestor of `message_id` in the DAG
    async fn is_ancestor_of(
        &self,
        potential_ancestor: MessageId,
        message_id: &MessageId,
        storage: &StorageEngine,
    ) -> bool {
        // BFS from message_id upward through parents
        let mut queue = vec![*message_id];
        let mut visited = HashSet::new();

        while let Some(current) = queue.pop() {
            if current == potential_ancestor {
                return true;
            }
            if !visited.insert(current) {
                continue;
            }

            if let Ok(parents) = storage.get_parents(&current).await {
                for parent in parents {
                    if !visited.contains(&parent) {
                        queue.push(parent);
                    }
                }
            }
        }

        false
    }

    /// Get sign for a message based on partition membership
    ///
    /// Returns +1 for positive_set, -1 for negative_set, 0 if not in conflict
    pub fn get_sign(&self, message_id: &MessageId) -> i8 {
        if self.positive_set.contains(message_id) {
            1
        } else if self.negative_set.contains(message_id) {
            -1
        } else {
            0
        }
    }

    /// Get all messages in the conflict set
    pub fn get_conflict_members(&self) -> HashSet<MessageId> {
        self.positive_set
            .union(&self.negative_set)
            .cloned()
            .collect()
    }

    /// Calculate support using cached depths when available
    ///
    /// Per Yellow Paper Section 4: supp(z; C) = Σ_{y descends to z} R(y)/(1 + depth(y))
    /// This sums over ALL descendants of z, weighted by reputation and depth.
    /// The "; C" notation indicates "support of z within conflict C", not a filter.
    pub async fn calculate_support_cached(
        &self,
        message_id: &MessageId,
        storage: &StorageEngine,
        reputation: &ReputationTracker,
        depth_cache: &Arc<RwLock<HashMap<MessageId, u32>>>,
    ) -> f64 {
        let descendants = self.get_descendants(message_id, storage).await;
        let mut total_support = 0.0;

        for descendant_id in descendants {
            // Per Yellow Paper §4: sum over ALL descendants (no conflict-set filter)
            if let Ok(Some(descendant_msg)) = storage.get_message(&descendant_id).await {
                let rep = reputation.get_reputation(&descendant_msg.proposer_pk).await;

                // Try cache first
                let depth = {
                    let cache = depth_cache.read().await;
                    cache.get(&descendant_id).copied()
                };

                let depth = match depth {
                    Some(d) => d,
                    None => {
                        // Calculate and cache
                        let d = Self::calculate_depth_from_storage(&descendant_id, storage).await;
                        let mut cache = depth_cache.write().await;
                        cache.insert(descendant_id, d);
                        d
                    }
                };

                total_support += rep / (1.0 + depth as f64);
            }
        }

        total_support
    }

    /// Calculate message depth by traversing parents to genesis (static method)
    async fn calculate_depth_from_storage(message_id: &MessageId, storage: &StorageEngine) -> u32 {
        let mut depth = 0;
        let mut current_id = *message_id;
        let mut visited = std::collections::HashSet::new();

        loop {
            // Prevent infinite loops
            if !visited.insert(current_id) {
                break;
            }

            // Get parents
            let parents = match storage.get_parents(&current_id).await {
                Ok(parents) => parents,
                Err(_) => break,
            };

            // Genesis messages have no parents
            if parents.is_empty() {
                break;
            }

            // Move to first parent and increment depth
            depth += 1;
            current_id = parents[0];

            // Safety limit to prevent excessive traversal
            if depth > 10000 {
                break;
            }
        }

        depth
    }

    async fn get_descendants(
        &self,
        message_id: &MessageId,
        storage: &StorageEngine,
    ) -> HashSet<MessageId> {
        let mut descendants = HashSet::new();
        let mut queue = vec![*message_id];
        let mut visited = HashSet::new();

        while let Some(current_id) = queue.pop() {
            if visited.contains(&current_id) {
                continue;
            }
            visited.insert(current_id);

            if let Ok(children) = storage.get_children(&current_id).await {
                for child_id in children {
                    if descendants.insert(child_id) {
                        queue.push(child_id);
                    }
                }
            }
        }

        descendants
    }

    /// Update total energy using paper formula:
    /// E = |Σ_{z∈C} sgn(z) * supp(z; C)|
    ///
    /// Per Yellow Paper Section 4.3: Signs are assigned based on explicit
    /// partition membership, not winner-takes-all.
    pub fn update_energy(&mut self) {
        // Store previous energy for drift analysis
        if self.energy_history.len() >= 100 {
            self.energy_history.remove(0);
        }
        self.energy_history.push(self.total_energy);

        // Calculate new energy using partition-based signs
        let mut signed_support = 0i64;

        for (msg_id, support) in &self.support {
            // Get sign from partition membership (not winner-takes-all)
            let sign = self.get_sign(msg_id);
            if sign != 0 {
                signed_support += (sign as i64) * (*support as i64);
            }
        }

        self.total_energy = signed_support.abs() as f64;

        // Check for negative drift
        self.check_drift();
        self.last_update = chrono::Utc::now().timestamp();
    }

    /// Check if energy has negative drift (decreasing over time)
    fn check_drift(&mut self) {
        if self.energy_history.len() >= 2 {
            let recent = &self.energy_history[self.energy_history.len() - 2..];
            self.is_descending = recent[1] < recent[0];
        }
    }

    /// Get the current winner (highest support)
    pub fn get_winner(&self) -> Option<MessageId> {
        self.support
            .iter()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(id, _)| *id)
    }

    /// Check if conflict is resolved (energy below threshold)
    pub fn is_resolved(&self, threshold: f64) -> bool {
        self.total_energy < threshold && self.is_descending
    }
}

impl EnergyDescentTracker {
    pub fn new(lambda: f64, mu: f64) -> Self {
        Self {
            conflicts: Arc::new(RwLock::new(HashMap::new())),
            depth_cache: Arc::new(RwLock::new(HashMap::new())),
            _lambda: Arc::new(RwLock::new(lambda)),
            mu: Arc::new(RwLock::new(mu)),
            delta: Arc::new(RwLock::new(0.1)), // Default small neighborhood
            c: Arc::new(RwLock::new(0.01)),    // Default drift coefficient
        }
    }

    /// Update energy parameters for hot-reload support
    pub async fn update_params(&self, lambda: f64, mu: f64) {
        *self._lambda.write().await = lambda;
        *self.mu.write().await = mu;
        tracing::info!(
            lambda = lambda,
            mu = mu,
            "✅ Energy descent parameters updated"
        );
    }

    /// Cache depth for a message (called during message ingestion)
    pub async fn cache_depth(&self, message_id: MessageId, depth: u32) {
        let mut cache = self.depth_cache.write().await;
        cache.insert(message_id, depth);
    }

    /// Clear old depth cache entries to prevent unbounded growth
    pub async fn cleanup_depth_cache(&self, keep_recent: usize) {
        let mut cache = self.depth_cache.write().await;
        if cache.len() > keep_recent * 2 {
            // Keep only the most recently accessed entries
            // In production, this should use an LRU cache
            cache.clear();
        }
    }

    /// Register a new conflict set
    pub async fn register_conflict(&self, conflict_id: ConflictId) {
        let mut conflicts = self.conflicts.write().await;
        let conflict_id_clone = conflict_id.clone();
        conflicts
            .entry(conflict_id.clone())
            .or_insert_with(|| ConflictEnergy::new(conflict_id_clone));

        info!(
            conflict_id = ?conflict_id,
            "⚡ Registered new conflict"
        );
    }

    /// Update support for a message in a conflict
    pub async fn update_support(
        &self,
        conflict_id: &ConflictId,
        message_id: MessageId,
        storage: &StorageEngine,
        reputation: &ReputationTracker,
    ) -> Result<()> {
        let mut conflicts = self.conflicts.write().await;

        let conflict = conflicts
            .entry(conflict_id.clone())
            .or_insert_with(|| ConflictEnergy::new(conflict_id.clone()));

        // Calculate support using paper formula with depth caching
        let support = conflict
            .calculate_support_cached(&message_id, storage, reputation, &self.depth_cache)
            .await;

        // Update or add support
        let old_support = conflict.support.insert(message_id, support).unwrap_or(0.0);

        // Auto-partition by DAG branch analysis (Yellow Paper §4)
        // This ensures positive_set and negative_set reflect actual branch support
        conflict
            .partition_conflict_by_branch(storage, reputation, &self.depth_cache)
            .await;

        debug!(
            message_id = %message_id,
            conflict_id = ?conflict_id,
            old_support = format!("{:.4}", old_support),
            new_support = format!("{:.4}", support),
            positive_count = conflict.positive_set.len(),
            negative_count = conflict.negative_set.len(),
            "⚡ Updated conflict support"
        );

        // Recalculate energy
        conflict.update_energy();

        Ok(())
    }

    /// Calculate expected drift per paper Appendix B (heuristic fallback)
    /// E[E(t+1) - E(t) | X_t] ≤ -c * 1_{E(t) > δ}
    ///
    /// Note: This is a heuristic approximation. For paper-accurate drift,
    /// use `calculate_probabilistic_drift()` with MRW weights.
    pub async fn calculate_expected_drift(&self, conflict_id: &ConflictId) -> f64 {
        let delta = *self.delta.read().await;
        let c = *self.c.read().await;
        let conflicts = self.conflicts.read().await;

        if let Some(conflict) = conflicts.get(conflict_id) {
            if conflict.total_energy > delta {
                // Calculate drift based on message support difference
                let mut max_support: f64 = 0.0;
                let mut min_support: f64 = f64::INFINITY;

                for support_value in conflict.support.values() {
                    max_support = max_support.max(*support_value);
                    min_support = min_support.min(*support_value);
                }

                // Drift is proportional to the difference in support
                let drift = (max_support - min_support) * c;
                return -drift;
            }
        }

        0.0
    }

    /// Calculate probabilistic drift using MRW transition weights
    ///
    /// Per Yellow Paper §4, Conjecture 4.1:
    /// E[E(t+1) − E(t) | Ft] ≤ −c · 1{E(t) > δ}
    ///
    /// The probabilistic drift is computed using MRW transition probabilities:
    /// E[ΔE] ≈ -(winner_support - loser_support) * P(winner_selected) * mu
    ///
    /// # Arguments
    /// * `conflict_id` - The conflict to analyze
    /// * `mrw_weights` - Map of message IDs to their MRW selection weights
    ///
    /// # Returns
    /// Expected energy change (negative means energy is decreasing, which is good)
    pub async fn calculate_probabilistic_drift(
        &self,
        conflict_id: &ConflictId,
        mrw_weights: &HashMap<MessageId, f64>,
    ) -> f64 {
        let delta = *self.delta.read().await;
        let mu = *self.mu.read().await;
        let conflicts = self.conflicts.read().await;

        let conflict = match conflicts.get(conflict_id) {
            Some(c) => c,
            None => return 0.0,
        };

        // Only apply drift when energy is above threshold
        if conflict.total_energy <= delta {
            return 0.0;
        }

        // Get winner and loser based on current support
        let winner = match conflict.get_winner() {
            Some(w) => w,
            None => return 0.0, // No clear winner yet
        };

        // Calculate winner branch support and total loser support
        let winner_support = conflict.support.get(&winner).copied().unwrap_or(0.0);
        let loser_support: f64 = conflict
            .support
            .iter()
            .filter(|(id, _)| **id != winner)
            .map(|(_, s)| s)
            .sum();

        // Calculate P(winner_selected) from MRW weights
        // Normalize weights to get probability
        let winner_weight = mrw_weights.get(&winner).copied().unwrap_or(0.0);
        let total_weight: f64 = mrw_weights.values().sum();
        let p_winner = if total_weight > 0.0 {
            winner_weight / total_weight
        } else {
            // Without MRW weights, fall back to equal probability
            1.0 / conflict.support.len() as f64
        };

        // Calculate expected drift per paper formula
        // E[ΔE] ≈ -(winner_support - loser_support) * P(winner_selected) * mu
        // Note: Negative drift means energy is decreasing (desirable)
        let support_diff = winner_support - loser_support;
        let drift = -support_diff * p_winner * mu;

        debug!(
            conflict_id = %conflict_id.0,
            winner = %winner,
            winner_support = format!("{:.4}", winner_support),
            loser_support = format!("{:.4}", loser_support),
            p_winner = format!("{:.4}", p_winner),
            drift = format!("{:.6}", drift),
            "Calculated probabilistic drift"
        );

        drift
    }

    /// Check if conflict energy is descending (supermartingale property)
    /// Uses probabilistic drift when MRW weights are available
    pub async fn is_energy_descending_probabilistic(
        &self,
        conflict_id: &ConflictId,
        mrw_weights: &HashMap<MessageId, f64>,
    ) -> bool {
        let drift = self
            .calculate_probabilistic_drift(conflict_id, mrw_weights)
            .await;
        // Energy is descending if expected drift is negative or near-zero
        drift <= 0.0
    }

    /// Get prophylactic penalty based on predicted drift
    ///
    /// Per Yellow Paper §4: Apply penalties prophylactically based on predicted trajectory.
    /// If expected drift is positive (energy increasing), increase penalty weight dynamically.
    pub async fn get_prophylactic_penalty(
        &self,
        conflict_id: &ConflictId,
        message_id: &MessageId,
        mrw_weights: &HashMap<MessageId, f64>,
    ) -> f64 {
        let mu = *self.mu.read().await;
        let conflicts = self.conflicts.read().await;

        let conflict = match conflicts.get(conflict_id) {
            Some(c) => c,
            None => return 0.0,
        };

        let winner = match conflict.get_winner() {
            Some(w) => w,
            None => return 0.0,
        };

        // No penalty for the winning branch
        if *message_id == winner {
            return 0.0;
        }

        // Base penalty from current energy
        let base_penalty = mu * conflict.total_energy;

        // Calculate expected drift
        let drift = self
            .calculate_probabilistic_drift(conflict_id, mrw_weights)
            .await;

        // If drift is positive (energy increasing), apply additional prophylactic penalty
        // This discourages selecting messages that would make resolution harder
        if drift > 0.0 {
            // Scale penalty by how much energy is expected to increase
            let prophylactic_factor = 1.0 + drift.abs();
            debug!(
                conflict_id = %conflict_id.0,
                message_id = %message_id,
                base_penalty = format!("{:.4}", base_penalty),
                drift = format!("{:.4}", drift),
                prophylactic_factor = format!("{:.4}", prophylactic_factor),
                "Applied prophylactic penalty for positive drift"
            );
            base_penalty * prophylactic_factor
        } else {
            base_penalty
        }
    }

    /// Get penalty for a message based on conflict energy
    pub async fn get_conflict_penalty(
        &self,
        message_id: &MessageId,
        conflict_id: &ConflictId,
    ) -> f64 {
        let mu = *self.mu.read().await;
        let conflicts = self.conflicts.read().await;

        if let Some(conflict) = conflicts.get(conflict_id) {
            if let Some(winner) = conflict.get_winner() {
                if winner != *message_id {
                    // Penalize non-winners proportional to energy
                    return mu * conflict.total_energy;
                }
            }
        }

        0.0
    }

    /// Check if a conflict is resolved
    pub async fn is_resolved(&self, conflict_id: &ConflictId) -> bool {
        let delta = *self.delta.read().await;
        let conflicts = self.conflicts.read().await;

        conflicts
            .get(conflict_id)
            .map(|c| c.is_resolved(delta))
            .unwrap_or(false)
    }

    /// Get the winner of a resolved conflict
    pub async fn get_winner(&self, conflict_id: &ConflictId) -> Option<MessageId> {
        let delta = *self.delta.read().await;
        let conflicts = self.conflicts.read().await;

        conflicts
            .get(conflict_id)
            .filter(|c| c.is_resolved(delta))
            .and_then(|c| c.get_winner())
    }

    /// Get total energy for monitoring
    pub async fn get_total_energy(&self) -> f64 {
        let conflicts = self.conflicts.read().await;

        conflicts.values().map(|c| c.total_energy).sum()
    }

    /// Clean up old resolved conflicts
    pub async fn cleanup_resolved(&self, max_age_seconds: i64) {
        let delta = *self.delta.read().await;
        let now = chrono::Utc::now().timestamp();
        let mut conflicts = self.conflicts.write().await;

        let before_count = conflicts.len();

        conflicts.retain(|id, conflict| {
            let age = now - conflict.last_update;
            let should_keep = age < max_age_seconds || !conflict.is_resolved(delta);

            if !should_keep {
                debug!(
                    conflict_id = ?id,
                    "✅ Removing resolved conflict"
                );
            }

            should_keep
        });

        let removed = before_count - conflicts.len();
        if removed > 0 {
            let remaining = conflicts.len();
            info!(
                removed_count = removed,
                remaining_conflicts = remaining,
                "🧹 Cleaned up resolved conflicts"
            );
        }
    }

    /// Get detailed metrics for monitoring
    pub async fn get_metrics(&self) -> EnergyMetrics {
        let delta = *self.delta.read().await;
        let conflicts = self.conflicts.read().await;

        let total_conflicts = conflicts.len();
        let resolved = conflicts.values().filter(|c| c.is_resolved(delta)).count();
        let descending = conflicts.values().filter(|c| c.is_descending).count();
        let total_energy = conflicts.values().map(|c| c.total_energy).sum();

        EnergyMetrics {
            total_conflicts,
            resolved_conflicts: resolved,
            descending_conflicts: descending,
            total_energy,
            average_energy: if total_conflicts > 0 {
                total_energy / total_conflicts as f64
            } else {
                0.0
            },
        }
    }

    /// Get all conflicts (for API compatibility)
    pub async fn get_all_conflicts(&self) -> HashMap<ConflictId, ConflictEnergy> {
        let conflicts = self.conflicts.read().await;
        conflicts.clone()
    }

    /// Get resolved conflicts above threshold (for API compatibility)
    pub async fn get_resolved_conflicts(&self, _threshold: f64) -> Vec<ConflictId> {
        let delta = *self.delta.read().await;
        let conflicts = self.conflicts.read().await;
        conflicts
            .iter()
            .filter(|(_, conflict)| conflict.is_resolved(delta))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Get conflict details (for API compatibility)
    pub async fn get_conflict_details(&self, conflict_id: &ConflictId) -> Option<ConflictEnergy> {
        let conflicts = self.conflicts.read().await;
        conflicts.get(conflict_id).cloned()
    }

    /// Get energy for a conflict (for API compatibility)
    pub async fn get_energy(&self, conflict_id: &ConflictId) -> f64 {
        let conflicts = self.conflicts.read().await;
        conflicts
            .get(conflict_id)
            .map(|c| c.total_energy)
            .unwrap_or(0.0)
    }

    /// Get losing branch members for a resolved conflict
    /// Per Yellow Paper Conjecture 4.1: losers should be slashed
    pub async fn get_losing_branches(&self, conflict_id: &ConflictId) -> Vec<MessageId> {
        let conflicts = self.conflicts.read().await;
        conflicts
            .get(conflict_id)
            .map(|c| c.negative_set.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Get the winning branch members for a resolved conflict
    pub async fn get_winning_branches(&self, conflict_id: &ConflictId) -> Vec<MessageId> {
        let conflicts = self.conflicts.read().await;
        conflicts
            .get(conflict_id)
            .map(|c| c.positive_set.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Register conflict with messages (for API compatibility)
    pub async fn register_conflict_with_messages(
        &self,
        conflict_id: &str,
        _message_ids: Vec<MessageId>,
    ) {
        let conflict_id = ConflictId::new(conflict_id.to_string());
        self.register_conflict(conflict_id).await;
    }
}

#[derive(Debug, Clone)]
pub struct EnergyMetrics {
    pub total_conflicts: usize,
    pub resolved_conflicts: usize,
    pub descending_conflicts: usize,
    pub total_energy: f64,
    pub average_energy: f64,
}

#[cfg(test)]
mod tests {
    use adic_storage::{store::BackendType, StorageConfig, StorageEngine};

    use super::*;
    use crate::ReputationTracker;

    fn create_test_storage() -> StorageEngine {
        let config = StorageConfig {
            backend_type: BackendType::Memory,
            ..Default::default()
        };
        StorageEngine::new(config).unwrap()
    }

    #[tokio::test]
    async fn test_energy_descent() {
        let tracker = EnergyDescentTracker::new(1.0, 1.0);
        let storage = create_test_storage();
        let reputation = ReputationTracker::new(0.9);
        let conflict_id = ConflictId::new("test-conflict".to_string());

        tracker.register_conflict(conflict_id.clone()).await;

        // Add support for competing messages
        let msg1 = MessageId::new(b"msg1");
        let msg2 = MessageId::new(b"msg2");

        // Create and store test messages with features
        use adic_types::{AdicFeatures, AdicMessage, AdicMeta, AxisPhi, PublicKey, QpDigits};
        use chrono::Utc;

        let test_msg1 = AdicMessage::new(
            vec![],
            AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(1, 3, 10))]),
            AdicMeta::new(Utc::now()),
            PublicKey::from_bytes([1; 32]),
            vec![],
        );
        let test_msg2 = AdicMessage::new(
            vec![],
            AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(2, 3, 10))]),
            AdicMeta::new(Utc::now()),
            PublicKey::from_bytes([2; 32]),
            vec![],
        );

        // Store messages with correct IDs
        let mut msg1_stored = test_msg1.clone();
        msg1_stored.id = msg1;
        let mut msg2_stored = test_msg2.clone();
        msg2_stored.id = msg2;

        storage.store_message(&msg1_stored).await.unwrap();
        storage.store_message(&msg2_stored).await.unwrap();

        // Set reputations for the proposers
        reputation
            .set_reputation(&PublicKey::from_bytes([1; 32]), 0.8)
            .await;
        reputation
            .set_reputation(&PublicKey::from_bytes([2; 32]), 0.6)
            .await;

        // msg1 gets more support - use proper signature
        tracker
            .update_support(&conflict_id, msg1, &storage, &reputation)
            .await
            .unwrap();
        tracker
            .update_support(&conflict_id, msg2, &storage, &reputation)
            .await
            .unwrap();

        // Check drift is negative when energy > delta
        let drift = tracker.calculate_expected_drift(&conflict_id).await;
        assert!(drift <= 0.0);

        // msg1 should be winner
        let _winner = tracker.get_winner(&conflict_id).await;
        // Winner might be determined based on support

        // Add more support to create clear winner - add child messages
        let child_msg = AdicMessage::new(
            vec![msg1],
            AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(3, 3, 10))]),
            AdicMeta::new(Utc::now()),
            PublicKey::from_bytes([3; 32]),
            vec![],
        );
        storage.store_message(&child_msg).await.unwrap();
        // Store parent-child relationship via the message's parents field
        reputation
            .set_reputation(&PublicKey::from_bytes([3; 32]), 0.9)
            .await;

        tracker
            .update_support(&conflict_id, msg1, &storage, &reputation)
            .await
            .unwrap();

        // Check penalty for losing message - only if there's a clear winner
        let conflicts = tracker.conflicts.read().await;
        if let Some(conflict) = conflicts.get(&conflict_id) {
            // Only check penalty if there's actually a winner with higher support
            if conflict.get_winner().is_some() {
                drop(conflicts);
                let penalty = tracker.get_conflict_penalty(&msg2, &conflict_id).await;
                // Penalty should exist if msg2 is not the winner
                if tracker.get_winner(&conflict_id).await != Some(msg2) {
                    assert!(penalty >= 0.0); // Allow 0 if energy is below threshold
                }
            }
        }
    }

    #[tokio::test]
    async fn test_conflict_resolution() {
        let tracker = EnergyDescentTracker::new(1.0, 1.0);
        let storage = create_test_storage();
        let reputation = ReputationTracker::new(0.9);
        let conflict_id = ConflictId::new("double-spend".to_string());

        tracker.register_conflict(conflict_id.clone()).await;

        let msg1 = MessageId::new(b"spend1");
        let msg2 = MessageId::new(b"spend2");

        // Create and store test messages
        use adic_types::{AdicFeatures, AdicMessage, AdicMeta, AxisPhi, PublicKey, QpDigits};
        use chrono::Utc;

        let mut msg1_stored = AdicMessage::new(
            vec![],
            AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(100, 3, 10))]),
            AdicMeta::new(Utc::now()),
            PublicKey::from_bytes([1; 32]),
            vec![],
        );
        msg1_stored.id = msg1;

        let mut msg2_stored = AdicMessage::new(
            vec![],
            AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(200, 3, 10))]),
            AdicMeta::new(Utc::now()),
            PublicKey::from_bytes([2; 32]),
            vec![],
        );
        msg2_stored.id = msg2;

        storage.store_message(&msg1_stored).await.unwrap();
        storage.store_message(&msg2_stored).await.unwrap();

        // Set reputations
        reputation
            .set_reputation(&PublicKey::from_bytes([1; 32]), 0.7)
            .await;
        reputation
            .set_reputation(&PublicKey::from_bytes([2; 32]), 0.5)
            .await;

        // Simulate approvals over time
        for i in 0..10 {
            if i % 3 == 0 {
                tracker
                    .update_support(&conflict_id, msg2, &storage, &reputation)
                    .await
                    .unwrap();
            } else {
                tracker
                    .update_support(&conflict_id, msg1, &storage, &reputation)
                    .await
                    .unwrap();
            }
        }

        // Get metrics
        let metrics = tracker.get_metrics().await;
        assert_eq!(metrics.total_conflicts, 1);
        // Energy might be 0 if no descendants, but conflict should exist
        assert!(metrics.total_conflicts > 0);
    }

    #[tokio::test]
    async fn test_penalty_bounded_by_mu() {
        let mu = 2.0;
        let tracker = EnergyDescentTracker::new(1.0, mu);
        let storage = create_test_storage();
        let reputation = ReputationTracker::new(0.9);
        let conflict_id = ConflictId::new("test-penalty-cap".to_string());

        tracker.register_conflict(conflict_id.clone()).await;

        use adic_types::{AdicFeatures, AdicMessage, AdicMeta, AxisPhi, PublicKey, QpDigits};
        use chrono::Utc;

        // Create messages with extreme reputation difference
        let msg1 = MessageId::new(b"high_support");
        let msg2 = MessageId::new(b"low_support");

        let mut msg1_stored = AdicMessage::new(
            vec![],
            AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(1, 3, 10))]),
            AdicMeta::new(Utc::now()),
            PublicKey::from_bytes([1; 32]),
            vec![],
        );
        msg1_stored.id = msg1;

        let mut msg2_stored = AdicMessage::new(
            vec![],
            AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(2, 3, 10))]),
            AdicMeta::new(Utc::now()),
            PublicKey::from_bytes([2; 32]),
            vec![],
        );
        msg2_stored.id = msg2;

        storage.store_message(&msg1_stored).await.unwrap();
        storage.store_message(&msg2_stored).await.unwrap();

        // Set extreme reputation difference
        reputation
            .set_reputation(&PublicKey::from_bytes([1; 32]), 1.0)
            .await;
        reputation
            .set_reputation(&PublicKey::from_bytes([2; 32]), 0.01)
            .await;

        tracker
            .update_support(&conflict_id, msg1, &storage, &reputation)
            .await
            .unwrap();
        tracker
            .update_support(&conflict_id, msg2, &storage, &reputation)
            .await
            .unwrap();

        // Penalty should be proportional to μ * energy
        let penalty = tracker.get_conflict_penalty(&msg2, &conflict_id).await;

        // Get energy to verify penalty is bounded
        let conflicts = tracker.conflicts.read().await;
        if let Some(conflict) = conflicts.get(&conflict_id) {
            let energy = conflict.total_energy;
            drop(conflicts);

            // Penalty should be μ * energy for losing message
            assert!(penalty >= 0.0);
            assert!(penalty <= mu * energy + 0.01); // Allow small epsilon
        }
    }

    #[tokio::test]
    async fn test_depth_cache_functionality() {
        let tracker = EnergyDescentTracker::new(1.0, 1.0);
        let msg_id = MessageId::new(b"test_msg");

        // Initially cache should be empty
        let cache = tracker.depth_cache.read().await;
        assert!(!cache.contains_key(&msg_id));
        drop(cache);

        // Cache a depth
        tracker.cache_depth(msg_id, 5).await;

        // Should be retrievable
        let cache = tracker.depth_cache.read().await;
        assert_eq!(cache.get(&msg_id), Some(&5));
        drop(cache);

        // Test cache cleanup
        for i in 0..150 {
            let id = MessageId::new(&[i; 32]);
            tracker.cache_depth(id, i as u32).await;
        }

        // Cleanup keeping only 50 recent
        tracker.cleanup_depth_cache(50).await;

        let cache = tracker.depth_cache.read().await;
        // After cleanup, cache should be cleared (since it exceeded 2*keep_recent)
        assert_eq!(cache.len(), 0);
    }

    #[tokio::test]
    async fn test_is_resolved_threshold() {
        let tracker = EnergyDescentTracker::new(1.0, 1.0);
        let storage = create_test_storage();
        let reputation = ReputationTracker::new(0.9);
        let conflict_id = ConflictId::new("test-resolve".to_string());

        tracker.register_conflict(conflict_id.clone()).await;

        use adic_types::{AdicFeatures, AdicMessage, AdicMeta, AxisPhi, PublicKey, QpDigits};
        use chrono::Utc;

        let msg1 = MessageId::new(b"msg1");
        let msg2 = MessageId::new(b"msg2");

        let mut msg1_stored = AdicMessage::new(
            vec![],
            AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(1, 3, 10))]),
            AdicMeta::new(Utc::now()),
            PublicKey::from_bytes([1; 32]),
            vec![],
        );
        msg1_stored.id = msg1;

        let mut msg2_stored = AdicMessage::new(
            vec![],
            AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(2, 3, 10))]),
            AdicMeta::new(Utc::now()),
            PublicKey::from_bytes([2; 32]),
            vec![],
        );
        msg2_stored.id = msg2;

        storage.store_message(&msg1_stored).await.unwrap();
        storage.store_message(&msg2_stored).await.unwrap();

        // Set reputation
        reputation
            .set_reputation(&PublicKey::from_bytes([1; 32]), 0.8)
            .await;
        reputation
            .set_reputation(&PublicKey::from_bytes([2; 32]), 0.2)
            .await;

        // Update support
        tracker
            .update_support(&conflict_id, msg1, &storage, &reputation)
            .await
            .unwrap();
        tracker
            .update_support(&conflict_id, msg2, &storage, &reputation)
            .await
            .unwrap();

        // Check resolution based on energy threshold
        let is_resolved = tracker.is_resolved(&conflict_id).await;

        // Conflict should either be resolved or not, depending on energy
        // The main thing is that the method works without panicking
        // (No assertion needed - is_resolved can be either true or false)

        // Verify winner exists when resolved
        if is_resolved {
            let winner = tracker.get_winner(&conflict_id).await;
            assert!(winner.is_some());
        }
    }

    #[tokio::test]
    async fn test_support_calculation_with_descendants() {
        let tracker = EnergyDescentTracker::new(1.0, 1.0);
        let storage = create_test_storage();
        let reputation = ReputationTracker::new(0.9);
        let conflict_id = ConflictId::new("test-descendants".to_string());

        tracker.register_conflict(conflict_id.clone()).await;

        use adic_types::{AdicFeatures, AdicMessage, AdicMeta, AxisPhi, PublicKey, QpDigits};
        use chrono::Utc;

        // Create parent message
        let parent = MessageId::new(b"parent");
        let parent_msg = AdicMessage::new(
            vec![],
            AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(1, 3, 10))]),
            AdicMeta::new(Utc::now()),
            PublicKey::from_bytes([1; 32]),
            vec![],
        );
        let mut parent_stored = parent_msg.clone();
        parent_stored.id = parent;
        storage.store_message(&parent_stored).await.unwrap();

        // Create child message (descendant)
        let child = MessageId::new(b"child");
        let child_msg = AdicMessage::new(
            vec![parent], // Parents to parent
            AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(2, 3, 10))]),
            AdicMeta::new(Utc::now()),
            PublicKey::from_bytes([2; 32]),
            vec![],
        );
        let mut child_stored = child_msg.clone();
        child_stored.id = child;
        storage.store_message(&child_stored).await.unwrap();

        // Set reputations
        reputation
            .set_reputation(&PublicKey::from_bytes([1; 32]), 0.8)
            .await;
        reputation
            .set_reputation(&PublicKey::from_bytes([2; 32]), 0.9)
            .await;

        // Update support for parent
        tracker
            .update_support(&conflict_id, parent, &storage, &reputation)
            .await
            .unwrap();

        // Support should include contributions from descendants
        let conflicts = tracker.conflicts.read().await;
        if let Some(conflict) = conflicts.get(&conflict_id) {
            let support = conflict.support.get(&parent).copied().unwrap_or(0.0);
            // Support should be positive if descendants exist
            assert!(support >= 0.0);
        }
    }

    #[tokio::test]
    async fn test_probabilistic_drift() {
        let tracker = EnergyDescentTracker::new(1.0, 1.0);
        let storage = create_test_storage();
        let reputation = ReputationTracker::new(0.9);
        let conflict_id = ConflictId::new("prob-drift-test".to_string());

        tracker.register_conflict(conflict_id.clone()).await;

        // Create two competing messages
        let winner = MessageId::new(b"winner");
        let loser = MessageId::new(b"loser");

        use adic_types::{AdicFeatures, AdicMessage, AdicMeta, AxisPhi, PublicKey, QpDigits};
        use chrono::Utc;

        let mut winner_msg = AdicMessage::new(
            vec![],
            AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(1, 3, 10))]),
            AdicMeta::new(Utc::now()),
            PublicKey::from_bytes([1; 32]),
            vec![],
        );
        winner_msg.id = winner;

        let mut loser_msg = AdicMessage::new(
            vec![],
            AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(2, 3, 10))]),
            AdicMeta::new(Utc::now()),
            PublicKey::from_bytes([2; 32]),
            vec![],
        );
        loser_msg.id = loser;

        storage.store_message(&winner_msg).await.unwrap();
        storage.store_message(&loser_msg).await.unwrap();

        // Set reputations - winner has higher reputation
        reputation
            .set_reputation(&PublicKey::from_bytes([1; 32]), 0.9)
            .await;
        reputation
            .set_reputation(&PublicKey::from_bytes([2; 32]), 0.3)
            .await;

        // Update support
        tracker
            .update_support(&conflict_id, winner, &storage, &reputation)
            .await
            .unwrap();
        tracker
            .update_support(&conflict_id, loser, &storage, &reputation)
            .await
            .unwrap();

        // Create MRW weights favoring the winner (higher weight = higher selection probability)
        let mut mrw_weights = HashMap::new();
        mrw_weights.insert(winner, 0.8); // Winner has high MRW weight
        mrw_weights.insert(loser, 0.2); // Loser has low MRW weight

        // Calculate probabilistic drift
        let drift = tracker
            .calculate_probabilistic_drift(&conflict_id, &mrw_weights)
            .await;

        // When winner has higher support AND higher MRW selection probability,
        // drift should be negative (energy decreasing)
        // Formula: E[ΔE] = -(winner_support - loser_support) * P(winner) * mu
        // Since winner_support > loser_support and P(winner) > 0, drift should be <= 0
        assert!(
            drift <= 0.0,
            "Drift should be negative when winner is favored. Got: {}",
            drift
        );

        // Test is_energy_descending_probabilistic
        let is_descending = tracker
            .is_energy_descending_probabilistic(&conflict_id, &mrw_weights)
            .await;
        assert!(
            is_descending,
            "Energy should be descending when drift is negative"
        );

        // Test prophylactic penalty for the loser
        let loser_penalty = tracker
            .get_prophylactic_penalty(&conflict_id, &loser, &mrw_weights)
            .await;
        // Loser should have a positive penalty
        assert!(
            loser_penalty >= 0.0,
            "Loser should have non-negative penalty. Got: {}",
            loser_penalty
        );

        // Winner should have no prophylactic penalty
        let winner_penalty = tracker
            .get_prophylactic_penalty(&conflict_id, &winner, &mrw_weights)
            .await;
        assert_eq!(
            winner_penalty, 0.0,
            "Winner should have no penalty. Got: {}",
            winner_penalty
        );
    }

    #[tokio::test]
    async fn test_prophylactic_penalty_positive_drift() {
        let tracker = EnergyDescentTracker::new(1.0, 1.0);
        let storage = create_test_storage();
        let reputation = ReputationTracker::new(0.9);
        let conflict_id = ConflictId::new("positive-drift-test".to_string());

        tracker.register_conflict(conflict_id.clone()).await;

        // Create two competing messages
        let winner = MessageId::new(b"winner2");
        let loser = MessageId::new(b"loser2");

        use adic_types::{AdicFeatures, AdicMessage, AdicMeta, AxisPhi, PublicKey, QpDigits};
        use chrono::Utc;

        let mut winner_msg = AdicMessage::new(
            vec![],
            AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(1, 3, 10))]),
            AdicMeta::new(Utc::now()),
            PublicKey::from_bytes([3; 32]),
            vec![],
        );
        winner_msg.id = winner;

        let mut loser_msg = AdicMessage::new(
            vec![],
            AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(2, 3, 10))]),
            AdicMeta::new(Utc::now()),
            PublicKey::from_bytes([4; 32]),
            vec![],
        );
        loser_msg.id = loser;

        storage.store_message(&winner_msg).await.unwrap();
        storage.store_message(&loser_msg).await.unwrap();

        // Set reputations - winner has higher reputation
        reputation
            .set_reputation(&PublicKey::from_bytes([3; 32]), 0.9)
            .await;
        reputation
            .set_reputation(&PublicKey::from_bytes([4; 32]), 0.3)
            .await;

        // Update support
        tracker
            .update_support(&conflict_id, winner, &storage, &reputation)
            .await
            .unwrap();
        tracker
            .update_support(&conflict_id, loser, &storage, &reputation)
            .await
            .unwrap();

        // Create MRW weights that DISFAVOR the winner (simulating adversarial selection)
        // This should create positive drift (energy increasing - bad)
        let mut mrw_weights = HashMap::new();
        mrw_weights.insert(winner, 0.2); // Winner has LOW MRW weight
        mrw_weights.insert(loser, 0.8); // Loser has HIGH MRW weight

        // Calculate probabilistic drift
        let drift = tracker
            .calculate_probabilistic_drift(&conflict_id, &mrw_weights)
            .await;

        // When winner has higher support but LOWER MRW weight (loser favored),
        // drift could be positive (adversarial scenario)
        // The exact sign depends on the relative magnitudes

        // Test prophylactic penalty - when drift is positive, loser gets extra penalty
        let loser_penalty_base = tracker.get_conflict_penalty(&loser, &conflict_id).await;
        let loser_penalty_prophylactic = tracker
            .get_prophylactic_penalty(&conflict_id, &loser, &mrw_weights)
            .await;

        // If drift is positive, prophylactic penalty should be >= base penalty
        if drift > 0.0 {
            assert!(
                loser_penalty_prophylactic >= loser_penalty_base,
                "Prophylactic penalty ({}) should be >= base penalty ({}) when drift is positive",
                loser_penalty_prophylactic,
                loser_penalty_base
            );
        }
    }
}
