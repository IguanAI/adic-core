pub mod random_walk;
pub mod selector;
pub mod trace;
pub mod walker;
pub mod weights;

#[cfg(test)]
mod selector_tests;
#[cfg(test)]
mod weights_tests;

use std::{collections::HashMap, sync::Arc};

use adic_consensus::ConsensusEngine;
use adic_storage::StorageEngine;
use adic_types::{AdicFeatures, AdicParams, MessageId, QpDigits};
use anyhow::Result;
pub use random_walk::MultiAxisRandomWalk;
pub use selector::{MrwSelector, ParentCandidate, SelectionParams};
use tokio::sync::RwLock;
pub use trace::{MrwTrace, SelectionStep};
pub use walker::{DagWalker, TransitionRow, WalkConfig, WalkResults};
pub use weights::{MrwWeights, WeightCalculator};

/// Multi-axis Random Walk Engine per ADIC Yellow Paper Section 3.2
pub struct MrwEngine {
    params: Arc<RwLock<AdicParams>>,
    selector: Arc<RwLock<MrwSelector>>,
    weight_calc: Arc<RwLock<WeightCalculator>>,
    random_walk: Arc<RwLock<MultiAxisRandomWalk>>,
    traces: Arc<RwLock<HashMap<String, MrwTrace>>>,
    // Metrics counters
    pub mrw_attempts_total: Option<Arc<prometheus::IntCounter>>,
    pub mrw_widens_total: Option<Arc<prometheus::IntCounter>>,
    pub mrw_selection_duration: Option<Arc<prometheus::Histogram>>,
}

impl MrwEngine {
    pub fn new(params: AdicParams) -> Self {
        let selection_params = SelectionParams::from_adic_params(&params);
        let walk_config = WalkConfig::from_adic_params(&params);
        let weight_calc =
            WeightCalculator::new_with_alpha(params.lambda, params.alpha, params.beta, params.mu);

        // Create the random walk engine
        let random_walk = MultiAxisRandomWalk::new(
            walk_config,
            weight_calc.clone(),
            params.rho.clone(),
            params.lambda,
            params.mu,
        );

        Self {
            params: Arc::new(RwLock::new(params)),
            selector: Arc::new(RwLock::new(MrwSelector::new(selection_params))),
            weight_calc: Arc::new(RwLock::new(weight_calc)),
            random_walk: Arc::new(RwLock::new(random_walk)),
            traces: Arc::new(RwLock::new(HashMap::new())),
            mrw_attempts_total: None,
            mrw_widens_total: None,
            mrw_selection_duration: None,
        }
    }

    /// Set metrics for MRW tracking
    pub fn set_metrics(
        &mut self,
        mrw_attempts_total: Arc<prometheus::IntCounter>,
        mrw_widens_total: Arc<prometheus::IntCounter>,
        mrw_selection_duration: Arc<prometheus::Histogram>,
    ) {
        self.mrw_attempts_total = Some(mrw_attempts_total);
        self.mrw_widens_total = Some(mrw_widens_total);
        self.mrw_selection_duration = Some(mrw_selection_duration);
    }

    /// Update MRW parameters for hot-reload support
    pub async fn update_params(&self, new_params: &AdicParams) {
        *self.params.write().await = new_params.clone();

        let weight_calc = WeightCalculator::new_with_alpha(
            new_params.lambda,
            new_params.alpha,
            new_params.beta,
            new_params.mu,
        );
        *self.weight_calc.write().await = weight_calc.clone();

        let selection_params = SelectionParams::from_adic_params(new_params);
        *self.selector.write().await = MrwSelector::new(selection_params);

        // Update random walk with new params
        let walk_config = WalkConfig::from_adic_params(new_params);
        *self.random_walk.write().await = MultiAxisRandomWalk::new(
            walk_config,
            weight_calc,
            new_params.rho.clone(),
            new_params.lambda,
            new_params.mu,
        );

        tracing::info!(
            lambda = new_params.lambda,
            alpha = new_params.alpha,
            beta = new_params.beta,
            mu = new_params.mu,
            walk_num_steps = new_params.walk_num_steps,
            walk_num_walkers = new_params.walk_num_walkers,
            "✅ MRW parameters updated"
        );
    }

    /// Select parents from the current tips using MRW algorithm
    pub async fn select_parents(
        &self,
        features: &AdicFeatures,
        tips: &[MessageId],
        storage: &StorageEngine,
        consensus: &ConsensusEngine,
    ) -> Result<Vec<MessageId>> {
        let start = std::time::Instant::now();

        // Update metrics - MRW selection attempt
        if let Some(ref counter) = self.mrw_attempts_total {
            counter.inc();
        }

        // Build parent candidates from tips
        let mut candidates = Vec::new();

        tracing::debug!("Building parent candidates from {} tips", tips.len());

        for tip_id in tips {
            // Get tip message from storage
            match storage.get_message(tip_id).await {
                Ok(Some(tip_msg)) => {
                    // Get LIVE reputation for the tip proposer
                    let reputation = consensus
                        .reputation
                        .get_reputation(&tip_msg.proposer_pk)
                        .await;
                    tracing::debug!(
                        "Tip {} proposer reputation: {:.2}",
                        hex::encode(&tip_id.as_bytes()[..8]),
                        reputation
                    );

                    // Calculate conflict penalty using paper-accurate energy descent
                    let conflict_penalty = if !tip_msg.meta.conflict.is_none() {
                        consensus
                            .get_conflict_penalty(tip_id, &tip_msg.meta.conflict)
                            .await
                    } else {
                        0.0
                    };

                    // Extract features as Vec<QpDigits>
                    let features: Vec<QpDigits> = tip_msg
                        .features
                        .phi
                        .iter()
                        .map(|axis_phi| axis_phi.qp_digits.clone())
                        .collect();

                    // Calculate message age in seconds for trust decay
                    let now = chrono::Utc::now();
                    let age_duration = now.signed_duration_since(tip_msg.meta.timestamp);
                    let age = age_duration.num_seconds() as f64;

                    candidates.push(ParentCandidate {
                        message_id: *tip_id,
                        features,
                        reputation,
                        conflict_penalty,
                        weight: 0.0,                  // Will be calculated later
                        axis_weights: HashMap::new(), // Will be filled by MRW
                        age,                          // Age in seconds for trust decay
                    });
                }
                Ok(None) => {
                    tracing::warn!("Tip {:?} not found in storage", tip_id);
                }
                Err(e) => {
                    tracing::warn!("Error fetching tip {:?}: {}", tip_id, e);
                }
            }
        }

        tracing::debug!(
            "Built {} parent candidates from {} tips",
            candidates.len(),
            tips.len()
        );

        // If no candidates were built, check if this is a genesis scenario
        if candidates.is_empty() {
            // Allow genesis message (no parents) only when there are no tips
            if tips.is_empty() {
                tracing::info!("No tips available - allowing genesis message with no parents");
                return Ok(vec![]); // Return empty parent list for genesis
            }
            return Err(anyhow::anyhow!(
                "No valid parent candidates found from {} tips",
                tips.len()
            ));
        }

        // Pre-filter candidates that don't meet minimum reputation (C3)
        let params = self.params.read().await;
        let valid_candidates: Vec<ParentCandidate> = candidates
            .into_iter()
            .filter(|c| c.reputation >= params.r_min)
            .collect();

        if valid_candidates.len() < (params.d + 1) as usize {
            return Err(anyhow::anyhow!(
                "Not enough valid candidates: {} available (need {}), {} filtered for reputation < {}",
                valid_candidates.len(),
                params.d + 1,
                tips.len() - valid_candidates.len(),
                params.r_min
            ));
        }
        // Execute true multi-step random walk per Yellow Paper Section 3.2
        // Transition kernel: Pr(t → y) ∝ exp(λ·proximity·trust − μ·conflict)
        // This implements a genuine Markov chain walk with mixing properties,
        // NOT the Bernoulli sampling approach in selector.select_parents()
        let random_walk = self.random_walk.read().await;
        let walk_results = random_walk
            .execute(features, &valid_candidates, storage, consensus)
            .await?;
        let d = params.d;
        drop(params); // Release read lock before acquiring again

        // Select d+1 parents from accumulated visit counts
        let selected_candidates =
            random_walk.select_parents_from_results(&walk_results, &valid_candidates, d)?;
        drop(random_walk); // Release lock

        // Validate C1-C3 constraints per Yellow Paper Definition 2.2
        let selector = self.selector.read().await;
        selector.validate_selection(features, &selected_candidates)?;
        drop(selector); // Release lock

        // Create trace from walk results
        let mut trace = MrwTrace::from_walk_results(&walk_results);
        let selected: Vec<MessageId> = selected_candidates.iter().map(|c| c.message_id).collect();
        trace.record_success(selected.clone());

        // Store the trace for debugging
        let trace_id = format!("mrw_{}", chrono::Utc::now().timestamp_millis());

        // Track widens from trace
        let widen_count = trace.widen_count;

        {
            let mut traces = self.traces.write().await;
            traces.insert(trace_id.clone(), trace);

            // Limit trace storage to 100 most recent traces
            if traces.len() > 100 {
                if let Some(oldest_key) = traces.keys().min().cloned() {
                    traces.remove(&oldest_key);
                }
            }
        }

        // Update metrics - widens and duration
        if widen_count > 0 {
            if let Some(ref counter) = self.mrw_widens_total {
                counter.inc_by(widen_count as u64);
            }
        }
        if let Some(ref histogram) = self.mrw_selection_duration {
            histogram.observe(start.elapsed().as_secs_f64());
        }

        tracing::debug!("MRW selection completed, trace stored: {}", trace_id);

        Ok(selected)
    }

    /// Get a specific MRW trace by ID
    pub async fn get_trace(&self, trace_id: &str) -> Option<MrwTrace> {
        let traces = self.traces.read().await;
        traces.get(trace_id).cloned()
    }

    /// Get all stored trace IDs
    pub async fn get_trace_ids(&self) -> Vec<String> {
        let traces = self.traces.read().await;
        let mut ids: Vec<String> = traces.keys().cloned().collect();
        ids.sort();
        ids.reverse(); // Most recent first
        ids
    }

    /// Get recent traces (up to specified limit)
    pub async fn get_recent_traces(&self, limit: usize) -> Vec<(String, MrwTrace)> {
        let traces = self.traces.read().await;
        let mut entries: Vec<_> = traces.iter().collect();
        entries.sort_by_key(|(k, _)| *k);
        entries.reverse(); // Most recent first
        entries
            .into_iter()
            .take(limit)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use adic_storage::{StorageConfig, StorageEngine};
    use adic_types::features::{AxisPhi, QpDigits};
    use chrono::Utc;

    use super::*;

    #[tokio::test]
    async fn test_mrw_engine_select_parents() {
        // Use relaxed q=1 for this test to avoid C1/C2 incompatibility
        // With rho=[2,2,1] and message at 0, all parents divisible by 9 are in the same ball
        // Real-world usage needs carefully designed feature space or relaxed parameters
        let params = AdicParams {
            q: 1, // Relax C2 diversity requirement for this test
            ..Default::default()
        };
        let engine = MrwEngine::new(params.clone());

        // Prepare in-memory storage with candidate tip messages
        let storage = std::sync::Arc::new(StorageEngine::new(StorageConfig::default()).unwrap());

        // For C1 to pass with rho=[2,2,1] and DEFAULT_P=3, we need:
        // - Axes 0,1: vp(diff) >= 2, meaning diff divisible by 3^2=9
        // - Axis 2: vp(diff) >= 1, meaning diff divisible by 3
        let mut tips: Vec<MessageId> = Vec::new();
        let feature_values = [0u64, 9, 18, 27, 36, 45, 54, 63, 72, 81];
        for (i, &feat) in feature_values.iter().enumerate() {
            let msg = adic_types::AdicMessage::new(
                vec![],
                adic_types::AdicFeatures::new(vec![
                    AxisPhi::new(0, QpDigits::from_u64(feat, 3, 10)),
                    AxisPhi::new(1, QpDigits::from_u64(feat, 3, 10)),
                    AxisPhi::new(2, QpDigits::from_u64(feat, 3, 10)),
                ]),
                adic_types::AdicMeta::new(Utc::now()),
                adic_types::PublicKey::from_bytes([i as u8; 32]), // Different proposers
                vec![],
            );
            tips.push(msg.id);
            storage.store_message(&msg).await.unwrap();
        }

        // Message features - 0 on all axes to be close to all parents
        let features = adic_types::AdicFeatures::new(vec![
            AxisPhi::new(0, QpDigits::from_u64(0, 3, 10)),
            AxisPhi::new(1, QpDigits::from_u64(0, 3, 10)),
            AxisPhi::new(2, QpDigits::from_u64(0, 3, 10)),
        ]);

        let consensus =
            adic_consensus::ConsensusEngine::new_standalone(params.clone(), storage.clone());
        let selected = engine
            .select_parents(&features, &tips, &storage, &consensus)
            .await
            .expect("selection should succeed");

        assert_eq!(selected.len(), (params.d + 1) as usize);
    }
}
