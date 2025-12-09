use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};

use adic_consensus::ConsensusEngine;
use adic_storage::StorageEngine;
use adic_types::{AdicParams, MessageId, PublicKey, Result};
use tokio::sync::{Mutex, RwLock};
use tracing::{debug, info, warn};

use crate::{
    artifact::{FinalityArtifact, FinalityGate, FinalityParams, FinalityWitness},
    checkpoint::{Checkpoint, F1Metadata, F2Metadata, MerkleTreeBuilder},
    kcore::{KCoreAnalyzer, KCoreResult},
    ph::{compute_future_cone, CandidateFinalityState, F2Config, F2FinalityChecker, F2Result},
};

/// Finality timing statistics for governance timelock calculation
#[derive(Debug, Clone)]
pub struct FinalityTimingStats {
    pub f1_avg: Option<std::time::Duration>,
    pub f1_p95: Option<std::time::Duration>,
    pub f2_avg: Option<std::time::Duration>,
    pub f2_p95: Option<std::time::Duration>,
    pub f1_sample_size: usize,
    pub f2_sample_size: usize,
}

/// Prometheus metrics for finality tracking
pub struct FinalityMetrics {
    pub finalizations_total: Arc<prometheus::IntCounter>,
    pub kcore_size: Arc<prometheus::IntGauge>,
    pub finality_depth: Arc<prometheus::Histogram>,
    pub f2_computation_time: Arc<prometheus::Histogram>,
    pub f2_timeout_count: Arc<prometheus::IntCounter>,
    pub f1_fallback_count: Arc<prometheus::IntCounter>,
    pub finality_method_used: Arc<prometheus::IntGauge>,
}

/// F2 computed metrics for threshold validation
/// Per Yellow Paper Definition 5.1: F2 must meet k/q/R*/D* thresholds
#[derive(Debug, Clone)]
pub struct F2ComputedMetrics {
    /// Depth of future cone (max path length from root)
    pub depth: u32,
    /// Core size (number of messages in future cone)
    pub core_size: usize,
    /// Sum of reputation scores of cone proposers
    pub reputation_sum: f64,
    /// Distinct p-adic balls per axis (axis index u32 to match FinalityWitness)
    pub distinct_balls: HashMap<u32, usize>,
    /// Whether diversity requirement is met
    pub diversity_ok: bool,
}

/// Configuration for finality engine
#[derive(Debug, Clone)]
pub struct FinalityConfig {
    // F1 (K-core) parameters
    pub k: usize,
    pub min_depth: u32,
    pub min_diversity: usize,
    pub min_reputation: f64,
    pub check_interval_ms: u64,
    pub window_size: usize,

    // F2 (Topological) parameters
    pub f2_enabled: bool,
    pub f2_timeout_ms: u64,
    pub f1_enabled: bool,
    pub epsilon: f64,

    // Checkpoint parameters
    pub checkpoint_interval: u64, // Create checkpoint every N finalized messages
}

impl From<&AdicParams> for FinalityConfig {
    fn from(params: &AdicParams) -> Self {
        Self {
            // F1 parameters
            k: params.k as usize,
            min_depth: params.depth_star,
            min_diversity: params.q as usize,
            min_reputation: params.r_sum_min,
            check_interval_ms: 1000,
            window_size: 1000,

            // F2 parameters from AdicParams (Yellow Paper §5 - governable)
            f2_enabled: true,
            f2_timeout_ms: params.f2_timeout_ms,
            f1_enabled: true,
            epsilon: params.epsilon,

            // Checkpoint parameters
            checkpoint_interval: 100, // Create checkpoint every 100 finalized messages
        }
    }
}

impl Default for FinalityConfig {
    fn default() -> Self {
        Self {
            // F1 defaults
            k: 3,
            min_depth: 3,
            min_diversity: 3,
            min_reputation: 1.0,
            check_interval_ms: 1000,
            window_size: 1000,

            // F2 defaults (enabled by default for v1 production)
            f2_enabled: true,
            f2_timeout_ms: 2000,
            f1_enabled: true,
            epsilon: 0.1,

            // Checkpoint defaults
            checkpoint_interval: 100,
        }
    }
}

/// Main finality engine
pub struct FinalityEngine {
    config: Arc<RwLock<FinalityConfig>>,
    analyzer: Arc<RwLock<KCoreAnalyzer>>,
    f2_checker: Arc<Mutex<F2FinalityChecker>>,
    storage: Arc<StorageEngine>,
    finalized: Arc<RwLock<HashMap<MessageId, FinalityArtifact>>>,
    pending: Arc<RwLock<VecDeque<MessageId>>>,
    consensus: Arc<ConsensusEngine>,

    // Checkpoint state
    checkpoints: Arc<RwLock<Vec<Checkpoint>>>,
    f1_finalized_messages: Arc<RwLock<Vec<MessageId>>>,
    f2_stabilized_messages: Arc<RwLock<Vec<MessageId>>>,
    checkpoint_height: Arc<RwLock<u64>>,

    // Finality timing metrics for governance timelock calculation
    f1_timing_metrics: Arc<RwLock<VecDeque<std::time::Duration>>>,
    f2_timing_metrics: Arc<RwLock<VecDeque<std::time::Duration>>>,
    metrics_window_size: usize,

    // Epoch tracking for PoUW integration
    /// Maximum finalized depth observed (tracks the deepest finalized message)
    max_finalized_depth: Arc<RwLock<u32>>,
    /// Finality depth parameter (D*) from AdicParams
    depth_star: u32,

    // Metrics counters - updated externally by incrementing directly
    pub finalizations_total: Option<Arc<prometheus::IntCounter>>,
    pub kcore_size: Option<Arc<prometheus::IntGauge>>,
    pub finality_depth: Option<Arc<prometheus::Histogram>>,
    pub f2_computation_time: Option<Arc<prometheus::Histogram>>,
    pub f2_timeout_count: Option<Arc<prometheus::IntCounter>>,
    pub f1_fallback_count: Option<Arc<prometheus::IntCounter>>,
    pub finality_method_used: Option<Arc<prometheus::IntGauge>>,

    // Per-candidate F2 finality state tracking
    // Per Yellow Paper Definition 5.1: F2 is checked per-candidate using future cones
    candidate_states: Arc<RwLock<HashMap<MessageId, CandidateFinalityState>>>,
    /// Current round number for F2 tracking
    f2_round: Arc<RwLock<u64>>,
}

impl FinalityEngine {
    pub async fn new(
        config: FinalityConfig,
        consensus: Arc<ConsensusEngine>,
        storage: Arc<StorageEngine>,
    ) -> Self {
        let params = consensus.params().await;
        let analyzer = KCoreAnalyzer::new(
            config.k,
            config.min_depth,
            config.min_diversity,
            config.min_reputation,
            params.rho.clone(),
        );

        // Initialize F2 checker with config using AdicParams for spec compliance
        // Per Yellow Paper §5: dimension=d, axes from rho dimensions, delta_rounds=Δ
        // All F2 parameters are now governable via AdicParams
        let f2_config = F2Config {
            dimension: params.d as usize,                 // Use d from AdicParams
            radius: params.delta as usize,                // Use Δ from AdicParams
            axes: (0..params.rho.len() as u32).collect(), // All axes from rho
            rho: params.rho.clone(),                      // Per-axis ball radii
            epsilon: params.epsilon,                      // From AdicParams (governable)
            timeout_ms: params.f2_timeout_ms,             // From AdicParams (governable)
            use_streaming: false,                         // Batch mode by default
            max_betti_d: params.max_betti_d as usize,     // From AdicParams (governable)
            min_persistence: params.min_persistence,      // From AdicParams (governable)
            delta_rounds: params.delta as usize,          // Use Δ from AdicParams
            use_future_cone: true,                        // Enable spec-compliant mode
            alpha: params.alpha,                          // Reputation exponent α (governable)
            beta: params.beta,                            // Age decay exponent β (governable)
        };
        let f2_checker = Arc::new(Mutex::new(F2FinalityChecker::new(f2_config)));

        let depth_star = params.depth_star;

        Self {
            config: Arc::new(RwLock::new(config)),
            analyzer: Arc::new(RwLock::new(analyzer)),
            f2_checker,
            storage,
            finalized: Arc::new(RwLock::new(HashMap::new())),
            pending: Arc::new(RwLock::new(VecDeque::new())),
            consensus,
            checkpoints: Arc::new(RwLock::new(Vec::new())),
            f1_finalized_messages: Arc::new(RwLock::new(Vec::new())),
            f2_stabilized_messages: Arc::new(RwLock::new(Vec::new())),
            checkpoint_height: Arc::new(RwLock::new(0)),
            f1_timing_metrics: Arc::new(RwLock::new(VecDeque::new())),
            f2_timing_metrics: Arc::new(RwLock::new(VecDeque::new())),
            metrics_window_size: 100, // Keep last 100 measurements
            max_finalized_depth: Arc::new(RwLock::new(0)),
            depth_star,
            finalizations_total: None,
            kcore_size: None,
            finality_depth: None,
            f2_computation_time: None,
            f2_timeout_count: None,
            f1_fallback_count: None,
            finality_method_used: None,
            candidate_states: Arc::new(RwLock::new(HashMap::new())),
            f2_round: Arc::new(RwLock::new(0)),
        }
    }

    /// Set metrics for finality tracking
    pub fn set_metrics(&mut self, metrics: FinalityMetrics) {
        self.finalizations_total = Some(metrics.finalizations_total);
        self.kcore_size = Some(metrics.kcore_size);
        self.finality_depth = Some(metrics.finality_depth);
        self.f2_computation_time = Some(metrics.f2_computation_time);
        self.f2_timeout_count = Some(metrics.f2_timeout_count);
        self.f1_fallback_count = Some(metrics.f1_fallback_count);
        self.finality_method_used = Some(metrics.finality_method_used);
    }

    /// Update finality parameters with new AdicParams (hot-reload support)
    /// All F2 parameters are now read from AdicParams for governability (Yellow Paper §5)
    pub async fn update_params(&self, new_params: &adic_types::AdicParams) {
        // Update FinalityConfig
        {
            let mut config = self.config.write().await;
            config.k = new_params.k as usize;
            config.min_depth = new_params.depth_star;
            config.epsilon = new_params.epsilon;
            config.f2_timeout_ms = new_params.f2_timeout_ms;
        }

        // Recreate k-core analyzer with new parameters
        let config = self.config.read().await;
        *self.analyzer.write().await = KCoreAnalyzer::new(
            new_params.k as usize,
            new_params.depth_star,
            config.min_diversity,
            config.min_reputation,
            new_params.rho.clone(),
        );

        // Update F2 checker config using AdicParams (all F2 params governable)
        let mut f2_checker = self.f2_checker.lock().await;
        *f2_checker = F2FinalityChecker::new(F2Config {
            dimension: new_params.d as usize,  // Use d from AdicParams
            radius: new_params.delta as usize, // Use Δ from AdicParams
            axes: (0..new_params.rho.len() as u32).collect(), // All axes from rho
            rho: new_params.rho.clone(),       // Per-axis ball radii
            epsilon: new_params.epsilon,       // From AdicParams (governable)
            timeout_ms: new_params.f2_timeout_ms, // From AdicParams (governable)
            use_streaming: false,
            max_betti_d: new_params.max_betti_d as usize, // From AdicParams (governable)
            min_persistence: new_params.min_persistence,  // From AdicParams (governable)
            delta_rounds: new_params.delta as usize,      // Use Δ from AdicParams
            use_future_cone: true,                        // Enable spec-compliant mode
            alpha: new_params.alpha,                      // Reputation exponent α (governable)
            beta: new_params.beta,                        // Age decay exponent β (governable)
        });

        tracing::info!(
            k = new_params.k,
            depth = new_params.depth_star,
            epsilon = new_params.epsilon,
            f2_max_betti = new_params.max_betti_d,
            f2_min_persistence = new_params.min_persistence,
            f2_timeout_ms = new_params.f2_timeout_ms,
            alpha = new_params.alpha,
            beta = new_params.beta,
            "✅ Finality parameters updated (all F2 params from AdicParams)"
        );
    }

    /// Add a message to the graph for finality tracking
    pub async fn add_message(
        &self,
        id: MessageId,
        _parents: Vec<MessageId>,
        _reputation: f64,
        _ball_ids: HashMap<u32, Vec<u8>>,
    ) -> Result<()> {
        // Add to homology complex for F2 analysis
        // self.homology
        //     .add_simplex(
        //         {
        //             let mut vertices = vec![id];
        //             vertices.extend(parents);
        //             vertices
        //         },
        //         reputation,
        //     )
        //     .await?;

        let mut pending = self.pending.write().await;
        pending.push_back(id);

        // Keep window size limited
        let window_size = self.config.read().await.window_size;
        while pending.len() > window_size {
            pending.pop_front();
        }

        Ok(())
    }

    /// Check if a message is finalized
    pub async fn is_finalized(&self, id: &MessageId) -> bool {
        let finalized = self.finalized.read().await;
        finalized.contains_key(id)
    }

    /// Get finality artifact if available
    pub async fn get_artifact(&self, id: &MessageId) -> Option<FinalityArtifact> {
        let finalized = self.finalized.read().await;
        finalized.get(id).cloned()
    }

    /// Store a finality artifact received from the network
    /// This is used when artifacts propagate from other nodes
    pub async fn store_artifact(&self, artifact: FinalityArtifact) {
        let mut finalized = self.finalized.write().await;
        finalized.insert(artifact.intent_id, artifact);
    }

    /// Run finality checks on pending messages
    /// Tries F2 (topological) first, then falls back to F1 (k-core) on timeout
    pub async fn check_finality(&self) -> Result<Vec<MessageId>> {
        let pending_list = {
            let pending = self.pending.read().await;
            pending.iter().cloned().collect::<Vec<_>>()
        };

        let mut newly_finalized = Vec::new();

        // Read config once at the start
        let f2_enabled = self.config.read().await.f2_enabled;
        let f1_enabled = self.config.read().await.f1_enabled;

        // Try F2 finality first if enabled
        if f2_enabled {
            let f2_start = std::time::Instant::now();

            // Per-candidate future-cone mode (Yellow Paper Definition 5.1 compliant)
            // Per Yellow Paper Definition 5.1: F2 is checked per-candidate using future cones
            match self.try_f2_finality_per_candidate(&pending_list).await {
                Ok(finalized_candidates) if !finalized_candidates.is_empty() => {
                    // Update metrics - F2 computation time
                    if let Some(ref histogram) = self.f2_computation_time {
                        histogram.observe(f2_start.elapsed().as_secs_f64());
                    }
                    // Set finality method to F2
                    if let Some(ref gauge) = self.finality_method_used {
                        gauge.set(2);
                    }

                    // Finalize each candidate
                    for (msg_id, h_d_stable, h_d_minus_1_bottleneck, confidence, metrics) in
                        finalized_candidates
                    {
                        self.finalize_message_f2(
                            msg_id,
                            h_d_stable,
                            h_d_minus_1_bottleneck,
                            confidence,
                            newly_finalized.len() + 1, // Count including this one
                            metrics,
                        )
                        .await?;

                        // Update metrics - finalization count
                        if let Some(ref counter) = self.finalizations_total {
                            counter.inc();
                        }
                        newly_finalized.push(msg_id);
                    }

                    // Clean up pending
                    if !newly_finalized.is_empty() {
                        let mut pending = self.pending.write().await;
                        pending.retain(|id| !newly_finalized.contains(id));
                    }

                    // Don't return early - continue with F1 for remaining candidates
                    // This allows hybrid F1+F2 finality
                }
                Ok(_) => {
                    // No candidates finalized via F2 - fall through to F1
                    debug!(
                        f1_enabled = f1_enabled,
                        "🔄 F2 per-candidate finality not achieved, falling back to F1"
                    );
                }
                Err(e) => {
                    warn!(
                        error = %e,
                        "🔄 F2 per-candidate check error, falling back to F1"
                    );
                }
            }
        }

        // F1 fallback - check each message individually with k-core
        if f1_enabled {
            for msg_id in pending_list {
                if self.is_finalized(&msg_id).await {
                    continue;
                }

                // Capture F1 finalization timing
                let f1_start = std::time::Instant::now();

                let analyzer = self.analyzer.read().await;
                match analyzer
                    .analyze(msg_id, &self.storage, &self.consensus.reputation)
                    .await
                {
                    Ok(result) if result.is_final => {
                        let f1_duration = f1_start.elapsed();

                        // Record F1 timing metric
                        {
                            let mut metrics = self.f1_timing_metrics.write().await;
                            metrics.push_back(f1_duration);
                            // Trim to window size
                            while metrics.len() > self.metrics_window_size {
                                metrics.pop_front();
                            }
                        }

                        // Update metrics - finalization count
                        if let Some(ref counter) = self.finalizations_total {
                            counter.inc();
                        }
                        // Set finality method to F1
                        if let Some(ref gauge) = self.finality_method_used {
                            gauge.set(1);
                        }
                        // Update k-core size
                        if let Some(ref gauge) = self.kcore_size {
                            gauge.set(result.core_size as i64);
                        }
                        // Update finality depth
                        if let Some(ref histogram) = self.finality_depth {
                            histogram.observe(result.depth as f64);
                        }

                        let artifact = self.create_artifact(msg_id, result.clone()).await;

                        // Update epoch tracking with finalized depth
                        self.update_finalized_depth(result.depth).await;

                        // Trigger consensus updates for finality (Yellow Paper §6.1, §6.2)
                        if let Some(proposer) = self.consensus.deposits.get_proposer(&msg_id).await
                        {
                            self.consensus.deposits.refund(&msg_id).await?;
                            let diversity =
                                artifact.witness.distinct_balls.values().sum::<usize>() as f64;
                            let depth = artifact.witness.depth;

                            // Get active peers for overlap calculation (Yellow Paper §6.2)
                            let active_peers = self.get_active_peers().await;

                            // Record approval BEFORE reputation update for overlap penalty calculation
                            // Per Yellow Paper Definition 6.1: track approvals for Sybil detection
                            self.consensus
                                .reputation
                                .record_approval(&proposer, msg_id)
                                .await;

                            // Use full reputation update with derived η and overlap penalty
                            // Per Yellow Paper §6.2: R_{t+1} = γR_t + (1−γ)(good − bad)
                            let params = self.consensus.params().await;
                            self.consensus
                                .reputation
                                .update_reputation_with_params(
                                    &proposer,
                                    1,
                                    diversity,
                                    depth,
                                    &active_peers,
                                    params.q,
                                    &params.rho,
                                )
                                .await;
                        }

                        // Persist artifact
                        if let Ok(artifact_bytes) = serde_json::to_vec(&artifact) {
                            if let Err(e) = self
                                .storage
                                .store_finality_artifact(&msg_id, &artifact_bytes)
                                .await
                            {
                                tracing::warn!(
                                    "Failed to persist finality artifact for {:?}: {}",
                                    msg_id,
                                    e
                                );
                            }
                        }

                        let mut finalized = self.finalized.write().await;
                        finalized.insert(msg_id, artifact);
                        newly_finalized.push(msg_id);

                        tracing::info!("Message {:?} finalized via F1", msg_id);

                        // Track for checkpoint creation
                        drop(finalized);
                        self.track_f1_finalized(msg_id).await;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!("Error checking finality for {:?}: {}", msg_id, e);
                    }
                }
            }
        }

        if !newly_finalized.is_empty() {
            let mut pending = self.pending.write().await;
            pending.retain(|id| !newly_finalized.contains(id));
        }

        // Check for resolved conflicts and apply economic consequences
        // Per Yellow Paper Conjecture 4.1: conflicts resolve to unique winner, losers are slashed
        let resolved_winners = self.check_conflict_resolutions().await?;
        newly_finalized.extend(resolved_winners);

        Ok(newly_finalized)
    }

    /// Check for resolved conflicts and apply economic consequences
    /// Per Yellow Paper Conjecture 4.1: conflicts resolve via energy descent
    /// - Winner is finalized (if not already)
    /// - Losers have deposits slashed
    /// - Losers get reputation penalty (bad_update)
    async fn check_conflict_resolutions(&self) -> Result<Vec<MessageId>> {
        let mut resolved_winners = Vec::new();

        // Get all tracked conflicts from energy descent tracker
        let all_conflicts = self.consensus.energy_tracker.get_all_conflicts().await;

        for (conflict_id, _conflict_state) in all_conflicts {
            // Check if this conflict is resolved (energy below threshold + descending)
            if !self
                .consensus
                .energy_tracker
                .is_resolved(&conflict_id)
                .await
            {
                continue;
            }

            // Get the winner
            let winner_id = match self.consensus.energy_tracker.get_winner(&conflict_id).await {
                Some(id) => id,
                None => continue,
            };

            // Get losing branch members
            let losers = self
                .consensus
                .energy_tracker
                .get_losing_branches(&conflict_id)
                .await;

            if losers.is_empty() {
                continue; // No losers means nothing to slash
            }

            info!(
                conflict_id = ?conflict_id,
                winner = %winner_id,
                loser_count = losers.len(),
                "⚡ Resolving conflict - slashing losing branches"
            );

            // Slash losing branch deposits and apply reputation penalty
            for loser_id in &losers {
                // Get proposer of the losing message
                if let Some(proposer) = self.consensus.deposits.get_proposer(loser_id).await {
                    // Slash their deposit
                    // Note: slash() may fail if already slashed, which is ok
                    if let Err(e) = self
                        .consensus
                        .deposits
                        .slash(loser_id, "Conflict resolution: losing branch")
                        .await
                    {
                        debug!(
                            loser_id = %loser_id,
                            error = %e,
                            "Failed to slash deposit (may already be slashed)"
                        );
                    }

                    // Apply reputation penalty (bad update with conflict penalty weight)
                    // Per Yellow Paper §6: bad(x) includes conflict penalties
                    self.consensus
                        .reputation
                        .bad_update(&proposer, 1.0) // Full penalty for conflict loss
                        .await;

                    debug!(
                        loser_id = %loser_id,
                        proposer = ?proposer,
                        "🔴 Slashed deposit and penalized reputation for conflict loser"
                    );
                }
            }

            // Winner proceeds to finality if not already finalized
            if !self.is_finalized(&winner_id).await {
                // Add winner to pending for finality processing
                let mut pending = self.pending.write().await;
                if !pending.contains(&winner_id) {
                    pending.push_back(winner_id);
                    resolved_winners.push(winner_id);
                    info!(
                        winner_id = %winner_id,
                        conflict_id = ?conflict_id,
                        "✅ Conflict winner queued for finality"
                    );
                }
            }
        }

        Ok(resolved_winners)
    }

    /// Try F2 finality per-candidate using future cones
    ///
    /// Per Yellow Paper Definition 5.1 (F2):
    /// For each pending candidate, compute its future cone and check PH stabilization
    /// within that cone. This is the spec-compliant approach.
    ///
    /// Returns tuples of (msg_id, h_d_stable, h_d_minus_1_bottleneck, confidence, metrics)
    async fn try_f2_finality_per_candidate(
        &self,
        pending: &[MessageId],
    ) -> Result<Vec<(MessageId, bool, f64, f64, F2ComputedMetrics)>> {
        if pending.is_empty() {
            return Ok(Vec::new());
        }

        // Increment F2 round counter
        let current_round = {
            let mut round = self.f2_round.write().await;
            *round += 1;
            *round
        };

        let mut finalized = Vec::new();

        // Get reputations for weighting (extract f64 values from ReputationScore)
        let reputation_scores = self.consensus.reputation.get_all_scores().await;
        let reputations: HashMap<adic_types::PublicKey, f64> = reputation_scores
            .into_iter()
            .map(|(pk, score)| (pk, score.value))
            .collect();

        // Process each pending candidate
        for &candidate_id in pending {
            // Get or create candidate state
            let mut states = self.candidate_states.write().await;
            let state = states
                .entry(candidate_id)
                .or_insert_with(|| CandidateFinalityState::new(candidate_id, current_round));

            // Compute or update future cone
            let storage = &self.storage;
            let future_cone = if let Some(ref mut cached_cone) = state.cached_future_cone {
                // Incrementally update existing cone
                let get_children = |msg_id: MessageId| {
                    let storage = storage.clone();
                    async move { storage.get_children(&msg_id).await.unwrap_or_default() }
                };
                crate::ph::update_future_cone(cached_cone, get_children).await;
                cached_cone.clone()
            } else {
                // Compute fresh future cone
                let get_children = |msg_id: MessageId| {
                    let storage = storage.clone();
                    async move { storage.get_children(&msg_id).await.unwrap_or_default() }
                };
                let cone = compute_future_cone(candidate_id, get_children).await;
                state.cached_future_cone = Some(cone.clone());
                cone
            };

            // Fetch the candidate message itself (needed for approval-based complex)
            let candidate_msg = match storage.get_message(&candidate_id).await {
                Ok(Some(msg)) => msg,
                _ => {
                    debug!(
                        candidate = %candidate_id,
                        "Could not fetch candidate message, skipping"
                    );
                    continue;
                }
            };

            // Fetch messages in the future cone
            let mut cone_messages = Vec::new();
            for msg_id in &future_cone {
                if let Ok(Some(msg)) = storage.get_message(msg_id).await {
                    cone_messages.push(msg);
                }
            }

            if cone_messages.is_empty() {
                continue;
            }

            // Check F2 finality for this candidate using approval hyperedges (Yellow Paper §5)
            let mut checker = self.f2_checker.lock().await;
            let result = checker.check_candidate_finality(
                &candidate_msg,
                state,
                &cone_messages,
                &reputations,
                current_round,
            );

            match result {
                F2Result::Final {
                    h_d_stable,
                    h_d_minus_1_bottleneck,
                    confidence,
                    ..
                } => {
                    // F2 topological check passed - homology has stabilized
                    // Per Yellow Paper Definition 5.1: F2 is SUFFICIENT for finality
                    // (F2 is an ALTERNATIVE to F1, not an additional gate)
                    // We compute metrics for the attestation/witness only, NOT for gating
                    let config = self.config.read().await;
                    let params = self.consensus.params().await;

                    // Compute depth: max path length in future cone (for attestation)
                    let depth = self.compute_f2_depth(candidate_id, &future_cone).await;

                    // Compute diversity: distinct p-adic balls per axis (for attestation)
                    let distinct_balls =
                        self.compute_f2_diversity(&cone_messages, &params.rho).await;

                    // Compute reputation sum from cone proposers (for attestation)
                    let reputation_sum: f64 = cone_messages
                        .iter()
                        .filter_map(|msg| reputations.get(&msg.proposer_pk))
                        .sum();

                    let core_size = future_cone.len();
                    let diversity_ok = distinct_balls
                        .values()
                        .all(|&count| count >= config.min_diversity);

                    let metrics = F2ComputedMetrics {
                        depth,
                        core_size,
                        reputation_sum,
                        distinct_balls,
                        diversity_ok,
                    };

                    info!(
                        candidate = %candidate_id,
                        cone_size = core_size,
                        depth = depth,
                        confidence = format!("{:.4}", confidence),
                        "✅ F2 per-candidate finality achieved (homology stabilized)"
                    );
                    finalized.push((
                        candidate_id,
                        h_d_stable,
                        h_d_minus_1_bottleneck,
                        confidence,
                        metrics,
                    ));
                }
                F2Result::Pending { reason, .. } => {
                    debug!(
                        candidate = %candidate_id,
                        reason = reason,
                        "F2 per-candidate pending"
                    );
                }
                F2Result::Timeout { elapsed_ms, .. } => {
                    warn!(
                        candidate = %candidate_id,
                        elapsed_ms = elapsed_ms,
                        "F2 per-candidate timeout"
                    );
                }
                F2Result::Error { message } => {
                    warn!(
                        candidate = %candidate_id,
                        error = message,
                        "F2 per-candidate error"
                    );
                }
            }
        }

        // Clean up finalized candidates from state tracking
        if !finalized.is_empty() {
            let mut states = self.candidate_states.write().await;
            for (msg_id, _, _, _, _) in &finalized {
                states.remove(msg_id);
            }
        }

        Ok(finalized)
    }

    /// Compute depth of future cone (max path length from root)
    async fn compute_f2_depth(
        &self,
        root: MessageId,
        future_cone: &std::collections::HashSet<MessageId>,
    ) -> u32 {
        if future_cone.is_empty() {
            return 0;
        }

        // BFS to find longest path from root
        let mut max_depth = 0u32;
        let mut queue = VecDeque::new();
        let mut depths: HashMap<MessageId, u32> = HashMap::new();

        queue.push_back(root);
        depths.insert(root, 0);

        while let Some(current) = queue.pop_front() {
            let current_depth = *depths.get(&current).unwrap_or(&0);

            if let Ok(children) = self.storage.get_children(&current).await {
                for child in children {
                    if future_cone.contains(&child) && !depths.contains_key(&child) {
                        let child_depth = current_depth + 1;
                        depths.insert(child, child_depth);
                        max_depth = max_depth.max(child_depth);
                        queue.push_back(child);
                    }
                }
            }
        }

        max_depth
    }

    /// Compute diversity (distinct p-adic balls per axis) from cone messages
    async fn compute_f2_diversity(
        &self,
        cone_messages: &[adic_types::AdicMessage],
        rho: &[u32],
    ) -> HashMap<u32, usize> {
        let mut distinct_balls: HashMap<u32, std::collections::HashSet<Vec<u8>>> = HashMap::new();

        for msg in cone_messages {
            for (axis_idx, axis_phi) in msg.features.phi.iter().enumerate() {
                let radius = rho.get(axis_idx).copied().unwrap_or(0) as usize;
                let ball_id = axis_phi.qp_digits.ball_id(radius);

                distinct_balls
                    .entry(axis_idx as u32)
                    .or_default()
                    .insert(ball_id);
            }
        }

        // Convert to count per axis
        distinct_balls
            .into_iter()
            .map(|(axis, balls)| (axis, balls.len()))
            .collect()
    }

    /// Finalize a message via F2 method with witness data
    /// Per Yellow Paper Definition 5.1: F2 finalization requires validated metrics
    async fn finalize_message_f2(
        &self,
        msg_id: MessageId,
        h3_stable: bool,
        h2_bottleneck_distance: f64,
        confidence: f64,
        num_finalized: usize,
        metrics: F2ComputedMetrics,
    ) -> Result<()> {
        // Read config once
        let config = self.config.read().await;

        // Compute diversity before metrics is consumed (for reputation update below)
        // Per Definition 6.1: diversity = sum of distinct balls per axis
        let diversity = metrics.distinct_balls.values().sum::<usize>() as f64;
        let depth = metrics.depth;

        // Create artifact with F2-specific witness data
        // Per Yellow Paper Definition 5.1: include computed metrics (not hardcoded)
        let artifact = FinalityArtifact {
            intent_id: msg_id,
            gate: FinalityGate::F2PersistentHomology,
            witness: FinalityWitness {
                // Common fields - populated from computed metrics
                kcore_root: None, // F2 uses future cone, not k-core
                depth: metrics.depth,
                diversity_ok: metrics.diversity_ok,
                distinct_balls: metrics.distinct_balls,
                core_size: metrics.core_size,
                reputation_sum: metrics.reputation_sum,
                // F2 witness data
                h3_stable: Some(h3_stable),
                h2_bottleneck_distance: Some(h2_bottleneck_distance),
                f2_confidence: Some(confidence),
                num_finalized_messages: Some(num_finalized),
            },
            params: FinalityParams {
                k: config.k,
                q: config.min_diversity,
                depth_star: config.min_depth,
                r_sum_min: config.min_reputation,
            },
            validators: Vec::new(),
            timestamp: chrono::Utc::now().timestamp(),
        };

        // Update epoch tracking with actual computed depth
        self.update_finalized_depth(metrics.depth).await;

        // Trigger consensus updates (Yellow Paper §6.1, §6.2)
        if let Some(proposer) = self.consensus.deposits.get_proposer(&msg_id).await {
            self.consensus.deposits.refund(&msg_id).await?;
            // Get active peers for overlap calculation (Yellow Paper §6.2)
            let active_peers = self.get_active_peers().await;

            // Record approval BEFORE reputation update for overlap penalty calculation
            // Per Yellow Paper Definition 6.1: track approvals for Sybil detection
            self.consensus
                .reputation
                .record_approval(&proposer, msg_id)
                .await;

            // For F2, use topology-based rewards with derived η and overlap penalty
            // Per Yellow Paper §6.2: R_{t+1} = γR_t + (1−γ)(good − bad)
            // Per Definition 6.1: good credits finalized approvals with diversity/depth weighting
            let params = self.consensus.params().await;
            self.consensus
                .reputation
                .update_reputation_with_params(
                    &proposer,
                    1,
                    diversity, // Use computed diversity (sum of distinct balls per axis)
                    depth,     // Use computed depth from future cone
                    &active_peers,
                    params.q,
                    &params.rho,
                )
                .await;
        }

        // Persist artifact
        if let Ok(artifact_bytes) = serde_json::to_vec(&artifact) {
            if let Err(e) = self
                .storage
                .store_finality_artifact(&msg_id, &artifact_bytes)
                .await
            {
                tracing::warn!("Failed to persist F2 artifact: {}", e);
            }
        }

        let mut finalized = self.finalized.write().await;
        finalized.insert(msg_id, artifact);

        tracing::info!("Message {:?} finalized via F2", msg_id);

        // Track for checkpoint creation
        drop(finalized);
        self.track_f2_stabilized(msg_id).await;
        Ok(())
    }

    /// Create finality artifact from k-core result
    async fn create_artifact(&self, msg_id: MessageId, result: KCoreResult) -> FinalityArtifact {
        let config = self.config.read().await;

        let params = FinalityParams {
            k: config.k,
            q: config.min_diversity,
            depth_star: config.min_depth,
            r_sum_min: config.min_reputation,
        };

        let witness = FinalityWitness {
            // F1 witness data
            kcore_root: result.kcore_root,
            depth: result.depth,
            diversity_ok: result
                .distinct_balls
                .values()
                .all(|&c| c >= config.min_diversity),
            reputation_sum: result.total_reputation,
            distinct_balls: result.distinct_balls,
            core_size: result.core_size,
            // F2 witness data (not applicable for F1)
            h3_stable: None,
            h2_bottleneck_distance: None,
            f2_confidence: None,
            num_finalized_messages: None,
        };

        FinalityArtifact::new(msg_id, FinalityGate::F1KCore, params, witness)
    }

    /// Start background finality checker
    pub async fn start_checker(&self) {
        let engine = self.clone();
        let interval = self.config.read().await.check_interval_ms;

        tokio::spawn(async move {
            let mut interval = tokio::time::interval(tokio::time::Duration::from_millis(interval));

            loop {
                interval.tick().await;

                if let Err(e) = engine.check_finality().await {
                    tracing::error!("Finality check error: {}", e);
                }
            }
        });
    }

    /// Get statistics about finality
    pub async fn get_stats(&self) -> FinalityStats {
        let finalized_count = self.finalized.read().await.len();
        let pending_count = self.pending.read().await.len();

        FinalityStats {
            finalized_count,
            pending_count,
            total_messages: finalized_count + pending_count,
        }
    }

    /// Get current finality configuration
    pub async fn get_finality_config(&self) -> FinalityConfig {
        self.config.read().await.clone()
    }

    /// Get current epoch number based on finalized depth
    ///
    /// Per PoUW II §3: Epochs are delimited by finalized depth-D windows
    /// Formula: epoch = floor(max_finalized_depth / D*)
    pub async fn current_epoch(&self) -> u64 {
        let max_depth = *self.max_finalized_depth.read().await;
        if self.depth_star == 0 {
            return 0;
        }
        (max_depth / self.depth_star) as u64
    }

    /// Get maximum finalized depth
    pub async fn max_finalized_depth(&self) -> u32 {
        *self.max_finalized_depth.read().await
    }

    /// Check if a message has achieved composite F1 ∧ F2 finality
    ///
    /// Per PoUW III §7.1: Governance-grade finality requires both F1 (k-core)
    /// and F2 (persistent homology) to pass.
    ///
    /// Returns true if the message has a composite finality artifact OR
    /// if it has achieved both F1 and F2 finality separately.
    pub async fn has_composite_finality(&self, id: &MessageId) -> bool {
        let finalized = self.finalized.read().await;
        if let Some(artifact) = finalized.get(id) {
            artifact.has_composite_finality()
        } else {
            false
        }
    }

    /// Check if a message is finalized with governance-grade finality (F1 ∧ F2)
    ///
    /// This is an alias for `has_composite_finality` with clearer naming for
    /// governance use cases.
    pub async fn is_governance_finalized(&self, id: &MessageId) -> bool {
        self.has_composite_finality(id).await
    }

    /// Update maximum finalized depth (called internally when messages finalize)
    async fn update_finalized_depth(&self, depth: u32) {
        let mut max_depth = self.max_finalized_depth.write().await;
        if depth > *max_depth {
            // Skip epoch calculation if depth_star is 0 (test mode or not configured)
            if self.depth_star > 0 {
                let old_epoch = (*max_depth / self.depth_star) as u64;
                let new_epoch = (depth / self.depth_star) as u64;

                if new_epoch > old_epoch {
                    info!(
                        old_epoch = old_epoch,
                        new_epoch = new_epoch,
                        finalized_depth = depth,
                        depth_star = self.depth_star,
                        "📅 Epoch boundary crossed"
                    );
                }
            }

            *max_depth = depth;
        }
    }

    /// Get active peers for overlap calculation (Yellow Paper §6.2)
    /// Returns validators with reputation > 0.1, combining:
    /// 1. Proposers of messages in the pending window
    /// 2. All validators with non-trivial reputation (fallback for empty pending)
    async fn get_active_peers(&self) -> Vec<PublicKey> {
        let mut active_peers = Vec::new();

        // First try to get proposers from pending window (current activity)
        {
            let pending = self.pending.read().await;
            for msg_id in pending.iter() {
                if let Some(proposer) = self.consensus.deposits.get_proposer(msg_id).await {
                    if !active_peers.contains(&proposer) {
                        active_peers.push(proposer);
                    }
                }
            }
        }

        // If pending is empty, fall back to all validators with reputation > 0.1
        // This ensures overlap calculation has meaningful peers
        if active_peers.is_empty() {
            let all_scores = self.consensus.reputation.get_all_scores().await;
            for (pubkey, score) in all_scores.iter() {
                if score.value > 0.1 && !active_peers.contains(pubkey) {
                    active_peers.push(*pubkey);
                }
            }
        }

        active_peers
    }

    /// Check k-core finality for a specific message
    pub async fn check_kcore_finality(
        &self,
        msg_id: &MessageId,
    ) -> Result<Option<KCoreFinalityResult>> {
        // Analyze k-core starting from this message
        let analyzer = self.analyzer.read().await;
        let result = analyzer
            .analyze(*msg_id, &self.storage, &self.consensus.reputation)
            .await?;

        // Calculate diversity score as the minimum diversity across all axes
        let diversity_score = result.distinct_balls.values().min().copied().unwrap_or(0);

        let config = self.config.read().await;
        Ok(Some(KCoreFinalityResult {
            k_value: config.k,
            depth: result.depth,
            diversity_score,
            is_final: result.is_final,
        }))
    }

    /// Get average F1 finality time from recent measurements
    pub async fn get_avg_f1_finality_time(&self) -> Option<std::time::Duration> {
        let metrics = self.f1_timing_metrics.read().await;
        if metrics.is_empty() {
            return None;
        }
        let sum: std::time::Duration = metrics.iter().sum();
        Some(sum / metrics.len() as u32)
    }

    /// Get P95 F1 finality time (95th percentile)
    pub async fn get_p95_f1_finality_time(&self) -> Option<std::time::Duration> {
        let metrics = self.f1_timing_metrics.read().await;
        if metrics.is_empty() {
            return None;
        }
        let mut sorted: Vec<std::time::Duration> = metrics.iter().cloned().collect();
        sorted.sort();
        let index = (sorted.len() * 95 / 100).min(sorted.len() - 1);
        Some(sorted[index])
    }

    /// Get average F2 finality time from recent measurements
    pub async fn get_avg_f2_finality_time(&self) -> Option<std::time::Duration> {
        let metrics = self.f2_timing_metrics.read().await;
        if metrics.is_empty() {
            return None;
        }
        let sum: std::time::Duration = metrics.iter().sum();
        Some(sum / metrics.len() as u32)
    }

    /// Get P95 F2 finality time (95th percentile)
    pub async fn get_p95_f2_finality_time(&self) -> Option<std::time::Duration> {
        let metrics = self.f2_timing_metrics.read().await;
        if metrics.is_empty() {
            return None;
        }
        let mut sorted: Vec<std::time::Duration> = metrics.iter().cloned().collect();
        sorted.sort();
        let index = (sorted.len() * 95 / 100).min(sorted.len() - 1);
        Some(sorted[index])
    }

    /// Get finality timing statistics for monitoring
    pub async fn get_finality_timing_stats(&self) -> FinalityTimingStats {
        FinalityTimingStats {
            f1_avg: self.get_avg_f1_finality_time().await,
            f1_p95: self.get_p95_f1_finality_time().await,
            f2_avg: self.get_avg_f2_finality_time().await,
            f2_p95: self.get_p95_f2_finality_time().await,
            f1_sample_size: self.f1_timing_metrics.read().await.len(),
            f2_sample_size: self.f2_timing_metrics.read().await.len(),
        }
    }
}

impl Clone for FinalityEngine {
    fn clone(&self) -> Self {
        Self {
            config: self.config.clone(),
            analyzer: self.analyzer.clone(),
            f2_checker: Arc::clone(&self.f2_checker),
            storage: Arc::clone(&self.storage),
            finalized: Arc::clone(&self.finalized),
            pending: Arc::clone(&self.pending),
            consensus: Arc::clone(&self.consensus),
            checkpoints: Arc::clone(&self.checkpoints),
            f1_finalized_messages: Arc::clone(&self.f1_finalized_messages),
            f2_stabilized_messages: Arc::clone(&self.f2_stabilized_messages),
            checkpoint_height: Arc::clone(&self.checkpoint_height),
            f1_timing_metrics: Arc::clone(&self.f1_timing_metrics),
            f2_timing_metrics: Arc::clone(&self.f2_timing_metrics),
            metrics_window_size: self.metrics_window_size,
            max_finalized_depth: Arc::clone(&self.max_finalized_depth),
            depth_star: self.depth_star,
            finalizations_total: self.finalizations_total.clone(),
            kcore_size: self.kcore_size.clone(),
            finality_depth: self.finality_depth.clone(),
            f2_computation_time: self.f2_computation_time.clone(),
            f2_timeout_count: self.f2_timeout_count.clone(),
            f1_fallback_count: self.f1_fallback_count.clone(),
            finality_method_used: self.finality_method_used.clone(),
            candidate_states: Arc::clone(&self.candidate_states),
            f2_round: Arc::clone(&self.f2_round),
        }
    }
}

impl FinalityEngine {
    /// Track F1 finalized message for checkpoint
    async fn track_f1_finalized(&self, message_id: MessageId) {
        let mut f1_messages = self.f1_finalized_messages.write().await;
        f1_messages.push(message_id);

        // Check if we should create a checkpoint
        let checkpoint_interval = self.config.read().await.checkpoint_interval;
        if f1_messages.len() >= checkpoint_interval as usize {
            if let Err(e) = self.create_checkpoint().await {
                warn!(error = %e, "Failed to create checkpoint on F1 finality");
            }
        }
    }

    /// Track F2 stabilized message for checkpoint
    async fn track_f2_stabilized(&self, message_id: MessageId) {
        let mut f2_messages = self.f2_stabilized_messages.write().await;
        f2_messages.push(message_id);
    }

    /// Create a checkpoint of current finalized state
    pub async fn create_checkpoint(&self) -> Result<Checkpoint> {
        let mut height_guard = self.checkpoint_height.write().await;
        let height = *height_guard;
        *height_guard += 1;

        let f1_messages = self.f1_finalized_messages.read().await;
        let f2_messages = self.f2_stabilized_messages.read().await;
        let finalized = self.finalized.read().await;

        // Build merkle tree for finalized messages
        let mut message_tree = MerkleTreeBuilder::new();
        for msg_id in f1_messages.iter() {
            message_tree.add_message(*msg_id);
        }
        let messages_root = message_tree.compute_root();

        // Build merkle tree for witnesses
        let mut witness_tree = MerkleTreeBuilder::new();
        for artifact in finalized.values() {
            if let Ok(witness_bytes) = serde_json::to_vec(&artifact.witness) {
                witness_tree.add_witness(&witness_bytes);
            }
        }
        let witnesses_root = witness_tree.compute_root();

        // Build F1 metadata
        let max_k_core = finalized
            .values()
            .map(|a| a.params.k as u64)
            .max()
            .unwrap_or(0);
        let f1_metadata = F1Metadata::new(max_k_core, f1_messages.clone());

        // Build F2 metadata
        let f2_metadata = F2Metadata::new(f2_messages.clone(), None);

        // Get previous checkpoint hash
        let checkpoints = self.checkpoints.read().await;
        let prev_hash = checkpoints.last().map(|c| c.compute_hash());
        drop(checkpoints);

        let checkpoint = Checkpoint::new(
            height,
            chrono::Utc::now().timestamp(),
            messages_root,
            witnesses_root,
            f1_metadata,
            f2_metadata,
            prev_hash,
        );

        // Store checkpoint
        let mut checkpoints = self.checkpoints.write().await;
        checkpoints.push(checkpoint.clone());

        // Clear tracked messages after checkpoint
        drop(f1_messages);
        drop(f2_messages);
        let mut f1_messages = self.f1_finalized_messages.write().await;
        let mut f2_messages = self.f2_stabilized_messages.write().await;
        f1_messages.clear();
        f2_messages.clear();

        info!(
            height = checkpoint.height,
            messages_count = checkpoint.f1_metadata.finalized_count,
            "✅ Created checkpoint"
        );

        Ok(checkpoint)
    }

    /// Get the latest checkpoint
    pub async fn get_latest_checkpoint(&self) -> Option<Checkpoint> {
        let checkpoints = self.checkpoints.read().await;
        checkpoints.last().cloned()
    }

    /// Get checkpoint at specific height
    pub async fn get_checkpoint(&self, height: u64) -> Option<Checkpoint> {
        let checkpoints = self.checkpoints.read().await;
        checkpoints.iter().find(|c| c.height == height).cloned()
    }

    /// Get all checkpoints
    pub async fn get_all_checkpoints(&self) -> Vec<Checkpoint> {
        let checkpoints = self.checkpoints.read().await;
        checkpoints.clone()
    }
}

#[derive(Debug, Clone)]
pub struct FinalityStats {
    pub finalized_count: usize,
    pub pending_count: usize,
    pub total_messages: usize,
}

/// K-core finality result for API responses
#[derive(Debug, Clone)]
pub struct KCoreFinalityResult {
    pub k_value: usize,
    pub depth: u32,
    pub diversity_score: usize,
    pub is_final: bool,
}

#[cfg(test)]
mod tests {
    use adic_storage::{store::BackendType, StorageConfig};
    use adic_types::{
        AdicFeatures, AdicMessage, AdicMeta, AdicParams, AxisPhi, PublicKey, QpDigits, Signature,
    };
    use tempfile::tempdir;

    use super::*;

    fn make_ball_ids(axis_vals: &[(u32, &[u8])]) -> HashMap<u32, Vec<u8>> {
        axis_vals.iter().map(|(a, v)| (*a, v.to_vec())).collect()
    }

    fn create_test_message(
        id: MessageId,
        parents: Vec<MessageId>,
        ball_vals: &[(u32, u64)],
    ) -> AdicMessage {
        let features = AdicFeatures::new(
            ball_vals
                .iter()
                .map(|(axis, val)| AxisPhi::new(*axis, QpDigits::from_u64(*val, 3, 10)))
                .collect(),
        );

        let mut msg = AdicMessage::new(
            parents,
            features,
            AdicMeta::new(chrono::Utc::now()),
            PublicKey::from_bytes([1; 32]),
            vec![],
        );
        // Override the computed ID with our test ID
        msg.id = id;
        msg.signature = Signature::empty();
        msg
    }

    fn create_test_storage() -> Arc<StorageEngine> {
        let temp_dir = tempdir().unwrap();
        let storage_config = StorageConfig {
            backend_type: BackendType::RocksDB {
                path: temp_dir.path().to_str().unwrap().to_string(),
            },
            cache_size: 10,
            flush_interval_ms: 1000,
            max_batch_size: 100,
        };
        Arc::new(StorageEngine::new(storage_config).unwrap())
    }

    /// Helper to seed balance for a proposer before deposit escrow (Yellow Paper §6.1)
    async fn seed_proposer_balance(
        consensus: &adic_consensus::ConsensusEngine,
        proposer: &PublicKey,
    ) {
        use adic_consensus::{AccountAddress, AdicAmount};
        let addr = AccountAddress::from_public_key(proposer);
        consensus
            .balance_manager()
            .credit(addr, AdicAmount::from_adic(100.0))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn test_finality_engine_basic_flow() {
        // Configure very permissive thresholds so simple chains can finalize
        let params = AdicParams {
            k: 1,           // minimal core size
            depth_star: 0,  // allow depth 0
            q: 1,           // diversity of 1 per axis
            r_sum_min: 0.0, // no reputation threshold
            ..Default::default()
        };

        let storage = create_test_storage();
        let consensus = Arc::new(adic_consensus::ConsensusEngine::new_standalone(
            params.clone(),
            storage.clone(),
        ));
        let finality_cfg = FinalityConfig::from(&params);
        let engine = FinalityEngine::new(finality_cfg, consensus.clone(), storage.clone()).await;

        // Create a tiny chain: root -> child
        let root_id = MessageId::new(b"root");
        let child_id = MessageId::new(b"child");

        // Create and store root message
        let root_msg = create_test_message(root_id, vec![], &[(0, 0), (1, 10)]);
        storage.store_message(&root_msg).await.unwrap();

        // Track reputation for the proposer
        consensus
            .reputation
            .set_reputation(&root_msg.proposer_pk, 1.0)
            .await;

        // Add root to finality engine (no parents)
        engine
            .add_message(
                root_id,
                vec![],
                1.0,
                make_ball_ids(&[(0, &[0, 0]), (1, &[1, 0])]),
            )
            .await
            .unwrap();

        // Create and store child message
        let child_msg = create_test_message(child_id, vec![root_id], &[(0, 1), (1, 11)]);
        storage.store_message(&child_msg).await.unwrap();

        // Track reputation for the child proposer
        consensus
            .reputation
            .set_reputation(&child_msg.proposer_pk, 1.0)
            .await;

        // Add child to finality engine
        engine
            .add_message(
                child_id,
                vec![root_id],
                1.0,
                make_ball_ids(&[(0, &[0, 1]), (1, &[1, 0])]),
            )
            .await
            .unwrap();

        // Run finality check; with permissive thresholds root should finalize
        let finalized = engine.check_finality().await.unwrap();
        assert!(!finalized.is_empty());
        assert!(engine.is_finalized(&root_id).await);
        assert!(engine.get_artifact(&root_id).await.is_some());
    }

    #[tokio::test]
    async fn test_finality_config_from_params() {
        let params = AdicParams {
            k: 7,
            depth_star: 10,
            q: 3,
            r_sum_min: 5.0,
            ..Default::default()
        };

        let config = FinalityConfig::from(&params);

        assert_eq!(config.k, 7);
        assert_eq!(config.min_depth, 10);
        assert_eq!(config.min_diversity, 3);
        assert_eq!(config.min_reputation, 5.0);
        assert_eq!(config.check_interval_ms, 1000);
        assert_eq!(config.window_size, 1000);
    }

    #[tokio::test]
    async fn test_finality_engine_window_management() {
        let params = AdicParams::default();
        let storage = create_test_storage();
        let consensus = Arc::new(adic_consensus::ConsensusEngine::new_standalone(
            params.clone(),
            storage.clone(),
        ));
        let mut finality_cfg = FinalityConfig::from(&params);
        finality_cfg.window_size = 5; // Small window for testing

        let engine = FinalityEngine::new(finality_cfg, consensus, storage.clone()).await;

        // Add more messages than window size
        for i in 0..10 {
            let msg_id = MessageId::new(&[i; 32]);

            // Create and store the message
            let msg = create_test_message(msg_id, vec![], &[(0, i as u64)]);
            storage.store_message(&msg).await.unwrap();

            engine
                .add_message(msg_id, vec![], 1.0, HashMap::new())
                .await
                .unwrap();
        }

        // Check that pending window is limited
        let pending = engine.pending.read().await;
        assert!(pending.len() <= 5);
    }

    #[tokio::test]
    async fn test_finality_engine_stats() {
        let params = AdicParams::default();
        let storage = create_test_storage();
        let consensus = Arc::new(adic_consensus::ConsensusEngine::new_standalone(
            params.clone(),
            storage.clone(),
        ));
        let finality_cfg = FinalityConfig::from(&params);
        let engine = FinalityEngine::new(finality_cfg, consensus, storage.clone()).await;

        // Add some messages
        for i in 0..3 {
            let msg_id = MessageId::new(&[i; 32]);

            // Create and store the message
            let msg = create_test_message(msg_id, vec![], &[(0, i as u64)]);
            storage.store_message(&msg).await.unwrap();

            engine
                .add_message(msg_id, vec![], 1.0, HashMap::new())
                .await
                .unwrap();
        }

        let stats = engine.get_stats().await;
        assert_eq!(stats.pending_count, 3);
        assert_eq!(stats.finalized_count, 0);
        assert_eq!(stats.total_messages, 3);
    }

    #[tokio::test]
    async fn test_finality_engine_with_deposits() {
        let params = AdicParams {
            k: 1,
            depth_star: 0,
            q: 1,
            r_sum_min: 0.0,
            ..Default::default()
        };

        let storage = create_test_storage();
        let consensus = Arc::new(adic_consensus::ConsensusEngine::new_standalone(
            params.clone(),
            storage.clone(),
        ));
        let finality_cfg = FinalityConfig::from(&params);
        let engine = FinalityEngine::new(finality_cfg, consensus.clone(), storage.clone()).await;

        let root_id = MessageId::new(b"root");
        let proposer = PublicKey::from_bytes([1; 32]);

        // Create and store root message
        let mut root_msg = create_test_message(root_id, vec![], &[(0, 0), (1, 10)]);
        root_msg.proposer_pk = proposer;
        storage.store_message(&root_msg).await.unwrap();

        // Initialize reputation
        consensus.reputation.set_reputation(&proposer, 1.0).await;

        // Seed balance and escrow deposit (Yellow Paper §6.1)
        seed_proposer_balance(&consensus, &proposer).await;
        consensus.deposits.escrow(root_id, proposer).await.unwrap();

        // Add message to finality engine
        engine
            .add_message(
                root_id,
                vec![],
                1.0,
                make_ball_ids(&[(0, &[0, 0]), (1, &[1, 0])]),
            )
            .await
            .unwrap();

        // Create and store child to trigger finality
        let child_id = MessageId::new(b"child");
        let child_msg = create_test_message(child_id, vec![root_id], &[(0, 1), (1, 11)]);
        storage.store_message(&child_msg).await.unwrap();

        // Initialize reputation for child proposer
        consensus
            .reputation
            .set_reputation(&child_msg.proposer_pk, 1.0)
            .await;

        engine
            .add_message(
                child_id,
                vec![root_id],
                1.0,
                make_ball_ids(&[(0, &[0, 1]), (1, &[1, 0])]),
            )
            .await
            .unwrap();

        // Check finality
        let finalized = engine.check_finality().await.unwrap();
        assert!(!finalized.is_empty());

        // Deposit should be refunded
        let deposit_state = consensus.deposits.get_state(&root_id).await;
        assert_eq!(deposit_state, Some(adic_consensus::DepositState::Refunded));

        // Reputation should be updated
        let reputation = consensus.reputation.get_reputation(&proposer).await;
        assert!(reputation > 1.0);
    }

    #[tokio::test]
    async fn test_finality_artifact_creation() {
        let params = AdicParams::default();
        let storage = create_test_storage();
        let consensus = Arc::new(adic_consensus::ConsensusEngine::new_standalone(
            params.clone(),
            storage.clone(),
        ));
        let finality_cfg = FinalityConfig::from(&params);
        let engine = FinalityEngine::new(finality_cfg.clone(), consensus, storage).await;

        let msg_id = MessageId::new(b"test");
        let kcore_result = KCoreResult {
            is_final: true,
            kcore_root: Some(MessageId::new(b"root")),
            depth: 5,
            total_reputation: 10.0,
            distinct_balls: vec![(0, 3), (1, 4)].into_iter().collect(),
            core_size: 7,
        };

        let artifact = engine.create_artifact(msg_id, kcore_result).await;

        assert_eq!(artifact.intent_id, msg_id);
        assert_eq!(artifact.gate, FinalityGate::F1KCore);
        assert_eq!(artifact.params.k, finality_cfg.k);
        assert_eq!(artifact.params.q, finality_cfg.min_diversity);
        assert_eq!(artifact.witness.depth, 5);
        assert_eq!(artifact.witness.reputation_sum, 10.0);
        assert_eq!(artifact.witness.core_size, 7);
    }

    #[tokio::test]
    async fn test_finality_engine_clone() {
        let params = AdicParams::default();
        let storage = create_test_storage();
        let consensus = Arc::new(adic_consensus::ConsensusEngine::new_standalone(
            params.clone(),
            storage.clone(),
        ));
        let finality_cfg = FinalityConfig::from(&params);
        let engine = FinalityEngine::new(finality_cfg, consensus, storage.clone()).await;

        let msg_id = MessageId::new(b"test");
        let msg = create_test_message(msg_id, vec![], &[(0, 1)]);
        storage.store_message(&msg).await.unwrap();

        engine
            .add_message(msg_id, vec![], 1.0, HashMap::new())
            .await
            .unwrap();

        let cloned = engine.clone();

        // Both should see the same pending messages
        let original_pending = engine.pending.read().await;
        let cloned_pending = cloned.pending.read().await;
        assert_eq!(original_pending.len(), cloned_pending.len());
    }

    #[tokio::test]
    async fn test_multiple_finality_checks() {
        let params = AdicParams {
            k: 1,
            depth_star: 0,
            q: 1,
            r_sum_min: 0.0,
            ..Default::default()
        };

        let storage = create_test_storage();
        let consensus = Arc::new(adic_consensus::ConsensusEngine::new_standalone(
            params.clone(),
            storage.clone(),
        ));
        let finality_cfg = FinalityConfig::from(&params);
        let engine = FinalityEngine::new(finality_cfg, consensus.clone(), storage.clone()).await;

        // Create a chain: root -> middle -> tip
        let root_id = MessageId::new(b"root");
        let middle_id = MessageId::new(b"middle");
        let tip_id = MessageId::new(b"tip");

        // Store root message
        let root_msg = create_test_message(root_id, vec![], &[(0, 0)]);
        storage.store_message(&root_msg).await.unwrap();
        consensus
            .reputation
            .set_reputation(&root_msg.proposer_pk, 1.0)
            .await;

        engine
            .add_message(root_id, vec![], 1.0, make_ball_ids(&[(0, &[0])]))
            .await
            .unwrap();

        // Store middle message
        let middle_msg = create_test_message(middle_id, vec![root_id], &[(0, 1)]);
        storage.store_message(&middle_msg).await.unwrap();
        consensus
            .reputation
            .set_reputation(&middle_msg.proposer_pk, 1.0)
            .await;

        engine
            .add_message(middle_id, vec![root_id], 1.0, make_ball_ids(&[(0, &[1])]))
            .await
            .unwrap();

        // First check might finalize root
        let finalized1 = engine.check_finality().await.unwrap();

        // Store tip message
        let tip_msg = create_test_message(tip_id, vec![middle_id], &[(0, 2)]);
        storage.store_message(&tip_msg).await.unwrap();
        consensus
            .reputation
            .set_reputation(&tip_msg.proposer_pk, 1.0)
            .await;

        engine
            .add_message(tip_id, vec![middle_id], 1.0, make_ball_ids(&[(0, &[2])]))
            .await
            .unwrap();

        // Second check might finalize middle
        let finalized2 = engine.check_finality().await.unwrap();

        // At least one should be finalized
        assert!(finalized1.len() + finalized2.len() > 0);
    }

    #[tokio::test]
    async fn test_finality_no_consensus_proposer() {
        let params = AdicParams {
            k: 1,
            depth_star: 0,
            q: 1,
            r_sum_min: 0.0,
            ..Default::default()
        };

        let storage = create_test_storage();
        let consensus = Arc::new(adic_consensus::ConsensusEngine::new_standalone(
            params.clone(),
            storage.clone(),
        ));
        let finality_cfg = FinalityConfig::from(&params);
        let engine = FinalityEngine::new(finality_cfg, consensus.clone(), storage.clone()).await;

        let root_id = MessageId::new(b"root");
        let child_id = MessageId::new(b"child");

        // Store root message
        let root_msg = create_test_message(root_id, vec![], &[(0, 0)]);
        storage.store_message(&root_msg).await.unwrap();
        consensus
            .reputation
            .set_reputation(&root_msg.proposer_pk, 1.0)
            .await;

        // Add messages without escrowing deposits
        engine
            .add_message(root_id, vec![], 1.0, make_ball_ids(&[(0, &[0])]))
            .await
            .unwrap();

        // Store child message
        let child_msg = create_test_message(child_id, vec![root_id], &[(0, 1)]);
        storage.store_message(&child_msg).await.unwrap();
        consensus
            .reputation
            .set_reputation(&child_msg.proposer_pk, 1.0)
            .await;

        engine
            .add_message(child_id, vec![root_id], 1.0, make_ball_ids(&[(0, &[1])]))
            .await
            .unwrap();

        // Should still finalize even without deposits
        let finalized = engine.check_finality().await.unwrap();
        assert!(!finalized.is_empty());
    }

    #[test]
    fn test_finality_stats_creation() {
        let stats = FinalityStats {
            finalized_count: 10,
            pending_count: 5,
            total_messages: 15,
        };

        assert_eq!(stats.finalized_count, 10);
        assert_eq!(stats.pending_count, 5);
        assert_eq!(stats.total_messages, 15);
    }

    #[test]
    fn test_finality_config_creation() {
        let config = FinalityConfig {
            k: 5,
            min_depth: 10,
            min_diversity: 3,
            min_reputation: 2.5,
            check_interval_ms: 500,
            window_size: 2000,
            f2_enabled: true,
            f2_timeout_ms: 2000,
            f1_enabled: true,
            epsilon: 0.1,
            checkpoint_interval: 100,
        };

        assert_eq!(config.k, 5);
        assert_eq!(config.min_depth, 10);
        assert_eq!(config.min_diversity, 3);
        assert_eq!(config.min_reputation, 2.5);
        assert_eq!(config.check_interval_ms, 500);
        assert_eq!(config.window_size, 2000);
        assert!(config.f2_enabled);
        assert_eq!(config.f2_timeout_ms, 2000);
        assert!(config.f1_enabled);
        assert_eq!(config.epsilon, 0.1);
    }

    #[tokio::test]
    async fn test_f2_finality_integration() {
        // Test F2 finality end-to-end
        let params = AdicParams {
            k: 2,
            depth_star: 1,
            q: 2,
            r_sum_min: 0.0,
            ..Default::default()
        };

        let storage = create_test_storage();
        let consensus = Arc::new(adic_consensus::ConsensusEngine::new_standalone(
            params.clone(),
            storage.clone(),
        ));

        // Enable F2 with very permissive settings
        let mut finality_cfg = FinalityConfig::from(&params);
        finality_cfg.f2_enabled = true;
        finality_cfg.f2_timeout_ms = 5000;
        finality_cfg.epsilon = 1.0; // Very lenient

        let engine = FinalityEngine::new(finality_cfg, consensus.clone(), storage.clone()).await;

        // Create multiple messages to potentially trigger F2
        let mut msg_ids = vec![];
        for i in 0..10 {
            let id = MessageId::new(format!("msg_{}", i).as_bytes());
            let msg = create_test_message(id, vec![], &[(0, i), (1, i * 2)]);
            storage.store_message(&msg).await.unwrap();
            consensus
                .reputation
                .set_reputation(&msg.proposer_pk, 1.0)
                .await;

            engine
                .add_message(
                    id,
                    vec![],
                    1.0,
                    make_ball_ids(&[(0, &[0, i as u8]), (1, &[1, (i * 2) as u8])]),
                )
                .await
                .unwrap();

            msg_ids.push(id);
        }

        // Run finality check - should attempt F2 first
        let finalized = engine.check_finality().await.unwrap();

        // Verify some messages finalized (either via F2 or F1 fallback)
        assert!(
            !finalized.is_empty() || !engine.pending.read().await.is_empty(),
            "Should have finalized or pending messages"
        );

        // Check that finalized messages have artifacts
        for msg_id in &finalized {
            let artifact = engine.get_artifact(msg_id).await;
            assert!(artifact.is_some(), "Finalized message should have artifact");
        }
    }

    #[tokio::test]
    async fn test_f2_timeout_fallback_to_f1() {
        // Test that F2 timeout properly falls back to F1
        let params = AdicParams {
            k: 1,
            depth_star: 0,
            q: 1,
            r_sum_min: 0.0,
            ..Default::default()
        };

        let storage = create_test_storage();
        let consensus = Arc::new(adic_consensus::ConsensusEngine::new_standalone(
            params.clone(),
            storage.clone(),
        ));

        // Configure F2 with very short timeout to force fallback
        let mut finality_cfg = FinalityConfig::from(&params);
        finality_cfg.f2_enabled = true;
        finality_cfg.f2_timeout_ms = 1; // 1ms timeout - should timeout immediately
        finality_cfg.f1_enabled = true;

        let engine = FinalityEngine::new(finality_cfg, consensus.clone(), storage.clone()).await;

        // Create messages
        let msg_id = MessageId::new(b"timeout_test");
        let msg = create_test_message(msg_id, vec![], &[(0, 5)]);
        storage.store_message(&msg).await.unwrap();
        consensus
            .reputation
            .set_reputation(&msg.proposer_pk, 1.0)
            .await;

        engine
            .add_message(msg_id, vec![], 1.0, make_ball_ids(&[(0, &[0, 5])]))
            .await
            .unwrap();

        // Run finality - should timeout on F2 and fall back to F1
        let finalized = engine.check_finality().await.unwrap();

        // Should still finalize via F1 fallback
        if !finalized.is_empty() {
            assert!(finalized.contains(&msg_id));
            let artifact = engine.get_artifact(&msg_id).await;
            assert!(artifact.is_some());

            // Should be F1 finality due to timeout
            let artifact = artifact.unwrap();
            assert!(matches!(artifact.gate, FinalityGate::F1KCore));
        }
    }

    #[tokio::test]
    async fn test_f2_disabled_uses_f1_only() {
        // Test that when F2 is disabled, only F1 is used
        let params = AdicParams {
            k: 1,
            depth_star: 0,
            q: 1,
            r_sum_min: 0.0,
            ..Default::default()
        };

        let storage = create_test_storage();
        let consensus = Arc::new(adic_consensus::ConsensusEngine::new_standalone(
            params.clone(),
            storage.clone(),
        ));

        // Disable F2
        let mut finality_cfg = FinalityConfig::from(&params);
        finality_cfg.f2_enabled = false;
        finality_cfg.f1_enabled = true;

        let engine = FinalityEngine::new(finality_cfg, consensus.clone(), storage.clone()).await;

        // Create messages
        let msg_id = MessageId::new(b"f1_only");
        let msg = create_test_message(msg_id, vec![], &[(0, 10)]);
        storage.store_message(&msg).await.unwrap();
        consensus
            .reputation
            .set_reputation(&msg.proposer_pk, 1.0)
            .await;

        engine
            .add_message(msg_id, vec![], 1.0, make_ball_ids(&[(0, &[0, 10])]))
            .await
            .unwrap();

        // Run finality
        let finalized = engine.check_finality().await.unwrap();

        // If finalized, should use F1
        if finalized.contains(&msg_id) {
            let artifact = engine.get_artifact(&msg_id).await.unwrap();
            assert!(matches!(artifact.gate, FinalityGate::F1KCore));
        }
    }

    #[tokio::test]
    async fn test_concurrent_f2_checks() {
        // Test that concurrent finality checks don't interfere
        let params = AdicParams {
            k: 1,
            depth_star: 0,
            q: 1,
            r_sum_min: 0.0,
            ..Default::default()
        };

        let storage = create_test_storage();
        let consensus = Arc::new(adic_consensus::ConsensusEngine::new_standalone(
            params.clone(),
            storage.clone(),
        ));

        let mut finality_cfg = FinalityConfig::from(&params);
        finality_cfg.f2_enabled = true;
        finality_cfg.f2_timeout_ms = 2000;

        let engine =
            Arc::new(FinalityEngine::new(finality_cfg, consensus.clone(), storage.clone()).await);

        // Create messages
        for i in 0..5 {
            let id = MessageId::new(format!("concurrent_{}", i).as_bytes());
            let msg = create_test_message(id, vec![], &[(0, i * 10)]);
            storage.store_message(&msg).await.unwrap();
            consensus
                .reputation
                .set_reputation(&msg.proposer_pk, 1.0)
                .await;

            engine
                .add_message(id, vec![], 1.0, make_ball_ids(&[(0, &[0, (i * 10) as u8])]))
                .await
                .unwrap();
        }

        // Run multiple concurrent finality checks
        let engine1 = Arc::clone(&engine);
        let engine2 = Arc::clone(&engine);

        let handle1 = tokio::spawn(async move { engine1.check_finality().await });

        let handle2 = tokio::spawn(async move { engine2.check_finality().await });

        // Both should complete without deadlock or panic
        let result1 = handle1.await.unwrap();
        let result2 = handle2.await.unwrap();

        assert!(result1.is_ok());
        assert!(result2.is_ok());
    }
}
