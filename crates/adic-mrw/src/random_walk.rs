//! True Multi-Step Random Walk Algorithm
//!
//! Per ADIC Yellow Paper Section 3.2:
//! The MRW algorithm executes a coupled multi-axis random walk on the DAG,
//! using transition probabilities based on proximity, trust, and conflict penalties.
//!
//! Transition kernel: Pr(t → y) ∝ exp(λ·proximity·trust − μ·conflict)
//!
//! This replaces the one-step scoring approach with a true Markov chain walk.

use std::collections::HashMap;

use adic_consensus::ConsensusEngine;
use adic_math::proximity_score;
use adic_storage::StorageEngine;
use adic_types::{AdicFeatures, AxisId, MessageId, QpDigits, Result};
use rand::{prelude::*, rngs::StdRng, SeedableRng};
use tracing::{debug, trace};

use crate::{
    selector::ParentCandidate,
    walker::{DagWalker, TransitionRow, WalkConfig, WalkResults},
    weights::WeightCalculator,
};

/// Multi-axis random walk executor
///
/// Implements the true random walk algorithm per the ADIC papers:
/// 1. Initialize walkers at tips (weighted by initial scores)
/// 2. For each step:
///    a. Compute transition probabilities to parents
///    b. Sample next position (with restart probability)
///    c. Accumulate visit counts
/// 3. Return weighted samples for parent selection
pub struct MultiAxisRandomWalk {
    config: WalkConfig,
    weight_calc: WeightCalculator,
    rho: Vec<u32>,
    lambda: f64,
    mu: f64,
}

impl MultiAxisRandomWalk {
    /// Create a new random walk executor
    pub fn new(
        config: WalkConfig,
        weight_calc: WeightCalculator,
        rho: Vec<u32>,
        lambda: f64,
        mu: f64,
    ) -> Self {
        Self {
            config,
            weight_calc,
            rho,
            lambda,
            mu,
        }
    }

    /// Execute the coupled multi-axis random walk
    ///
    /// Returns walk results with accumulated visit counts for parent sampling.
    pub async fn execute(
        &self,
        msg_features: &AdicFeatures,
        tips: &[ParentCandidate],
        storage: &StorageEngine,
        consensus: &ConsensusEngine,
    ) -> Result<WalkResults> {
        if tips.is_empty() {
            return Ok(WalkResults::new());
        }

        let mut results = WalkResults::new();
        let mut rng = StdRng::from_entropy();

        // Initialize walkers at tips weighted by their initial scores
        let initial_weights = self.compute_initial_weights(msg_features, tips);
        let starting_tips =
            self.sample_starting_tips(&initial_weights, self.config.num_walkers, &mut rng);

        debug!(
            num_walkers = self.config.num_walkers,
            num_steps = self.config.num_steps,
            num_tips = tips.len(),
            "Starting multi-axis random walk"
        );

        // Create a lookup for tips by message ID
        let tip_map: HashMap<MessageId, &ParentCandidate> =
            tips.iter().map(|t| (t.message_id, t)).collect();

        // Execute each walker
        for (walker_id, start_tip) in starting_tips.iter().enumerate() {
            let mut walker = DagWalker::new(*start_tip, walker_id as u32);

            for _step in 0..self.config.num_steps {
                // Check for restart
                if rng.gen::<f64>() < self.config.restart_prob {
                    // Restart to a random tip
                    let restart_tip = self.sample_starting_tips(&initial_weights, 1, &mut rng);
                    if let Some(&new_start) = restart_tip.first() {
                        walker.restart(new_start);
                        results.add_restart();
                    }
                    continue;
                }

                // Get parents of current position
                let parents = match storage.get_parents(&walker.current).await {
                    Ok(p) => p,
                    Err(_) => {
                        // If we can't get parents, restart
                        let restart_tip = self.sample_starting_tips(&initial_weights, 1, &mut rng);
                        if let Some(&new_start) = restart_tip.first() {
                            walker.restart(new_start);
                            results.add_restart();
                        }
                        continue;
                    }
                };

                if parents.is_empty() {
                    // Genesis or orphan - restart
                    let restart_tip = self.sample_starting_tips(&initial_weights, 1, &mut rng);
                    if let Some(&new_start) = restart_tip.first() {
                        walker.restart(new_start);
                        results.add_restart();
                    }
                    continue;
                }

                // Compute transition probabilities to parents
                let mut row = TransitionRow::new(walker.current);

                for parent_id in &parents {
                    // Try to get parent info from tips first (cached)
                    if let Some(parent_candidate) = tip_map.get(parent_id) {
                        let weight = self.compute_transition_weight(
                            msg_features,
                            &parent_candidate.features,
                            parent_candidate.reputation,
                            parent_candidate.conflict_penalty,
                            parent_candidate.age,
                            None, // Use averaged proximity (legacy mode for now)
                        );
                        row.add_target(*parent_id, weight);
                    } else {
                        // Fetch from storage
                        if let Ok(Some(parent_msg)) = storage.get_message(parent_id).await {
                            let reputation = consensus
                                .reputation
                                .get_reputation(&parent_msg.proposer_pk)
                                .await;

                            let conflict_penalty = if !parent_msg.meta.conflict.is_none() {
                                consensus
                                    .get_conflict_penalty(parent_id, &parent_msg.meta.conflict)
                                    .await
                            } else {
                                0.0
                            };

                            let features: Vec<QpDigits> = parent_msg
                                .features
                                .phi
                                .iter()
                                .map(|ap| ap.qp_digits.clone())
                                .collect();

                            let age = (chrono::Utc::now() - parent_msg.meta.timestamp)
                                .num_seconds()
                                .max(0) as f64;

                            let weight = self.compute_transition_weight(
                                msg_features,
                                &features,
                                reputation,
                                conflict_penalty,
                                age,
                                None, // Use averaged proximity (legacy mode for now)
                            );
                            row.add_target(*parent_id, weight);
                        }
                    }
                }

                // Normalize to probabilities and sample
                row.normalize(self.config.temperature);

                if let Some(next) = row.sample(&mut rng) {
                    walker.step_to(next);

                    // Record axis-specific samples
                    for axis in 0..self.rho.len() as u32 {
                        results.record_axis_sample(axis, next);
                    }
                } else {
                    // No valid transition - restart
                    let restart_tip = self.sample_starting_tips(&initial_weights, 1, &mut rng);
                    if let Some(&new_start) = restart_tip.first() {
                        walker.restart(new_start);
                        results.add_restart();
                    }
                }
            }

            // Merge walker results
            results.merge_walker(&walker);

            trace!(
                walker_id = walker_id,
                steps = walker.steps,
                samples = walker.samples.len(),
                "Walker completed"
            );
        }

        debug!(
            total_steps = results.total_steps,
            total_restarts = results.total_restarts,
            unique_samples = results.samples.len(),
            "Random walk completed"
        );

        Ok(results)
    }

    /// Compute initial weights for tips
    fn compute_initial_weights(
        &self,
        msg_features: &AdicFeatures,
        tips: &[ParentCandidate],
    ) -> Vec<(MessageId, f64)> {
        tips.iter()
            .map(|tip| {
                let weight = self.compute_transition_weight(
                    msg_features,
                    &tip.features,
                    tip.reputation,
                    tip.conflict_penalty,
                    tip.age,
                    None, // Use averaged proximity for initial weights
                );
                (tip.message_id, weight.max(self.config.min_weight))
            })
            .collect()
    }

    /// Sample starting tips based on weights
    fn sample_starting_tips(
        &self,
        weights: &[(MessageId, f64)],
        count: u32,
        rng: &mut impl Rng,
    ) -> Vec<MessageId> {
        if weights.is_empty() {
            return Vec::new();
        }

        let total: f64 = weights.iter().map(|(_, w)| w).sum();
        if total <= 0.0 {
            // Uniform sampling if all weights are zero
            return weights
                .iter()
                .map(|(id, _)| *id)
                .choose_multiple(rng, count as usize);
        }

        let mut selected = Vec::new();
        for _ in 0..count {
            let threshold = rng.gen::<f64>() * total;
            let mut cumulative = 0.0;
            let mut found = false;

            for (id, weight) in weights {
                cumulative += weight;
                if threshold < cumulative {
                    selected.push(*id);
                    found = true;
                    break;
                }
            }

            // Fallback if we didn't select anything (floating point edge case)
            if !found {
                if let Some((id, _)) = weights.last() {
                    selected.push(*id);
                }
            }
        }

        selected
    }

    /// Compute transition weight for a target
    ///
    /// Per paper: weight = exp(λ·proximity·trust − μ·conflict)
    ///
    /// The `axis` parameter controls per-axis vs averaged proximity:
    /// - `Some(axis_id)`: Compute proximity only on the specified axis (per-axis mode)
    /// - `None`: Average proximity across all axes (legacy mode)
    fn compute_transition_weight(
        &self,
        msg_features: &AdicFeatures,
        target_features: &[QpDigits],
        reputation: f64,
        conflict_penalty: f64,
        age: f64,
        axis: Option<AxisId>,
    ) -> f64 {
        let proximity = match axis {
            Some(axis_id) => {
                // Per-axis mode: compute proximity on single axis only
                let axis_idx = axis_id.0 as usize;
                let rho = self.rho.get(axis_idx).copied().unwrap_or(2);
                if let Some(msg_phi) = msg_features.get_axis(axis_id) {
                    if let Some(target_phi) = target_features.get(axis_idx) {
                        proximity_score(&msg_phi.qp_digits, target_phi, rho)
                    } else {
                        0.0
                    }
                } else {
                    0.0
                }
            }
            None => {
                // Legacy mode: average proximity across all axes
                let mut total_proximity = 0.0;
                let mut axis_count = 0;

                for (axis_idx, rho) in self.rho.iter().enumerate() {
                    let axis_id = AxisId(axis_idx as u32);
                    if let Some(msg_phi) = msg_features.get_axis(axis_id) {
                        if let Some(target_phi) = target_features.get(axis_idx) {
                            let prox = proximity_score(&msg_phi.qp_digits, target_phi, *rho);
                            total_proximity += prox;
                            axis_count += 1;
                        }
                    }
                }

                if axis_count > 0 {
                    total_proximity / axis_count as f64
                } else {
                    0.0
                }
            }
        };

        // Compute trust with age decay
        let trust = self.weight_calc.compute_trust_with_age(reputation, age);

        // Transition weight: exp(λ·proximity·trust − μ·conflict)
        (self.lambda * proximity * trust - self.mu * conflict_penalty).exp()
    }

    /// Select parents from walk results
    ///
    /// Samples d+1 parents without replacement from the accumulated visit counts.
    pub fn select_parents_from_results(
        &self,
        results: &WalkResults,
        tips: &[ParentCandidate],
        d: u32,
    ) -> Result<Vec<ParentCandidate>> {
        let required = (d + 1) as usize;

        if results.samples.is_empty() {
            return Err(adic_types::AdicError::ParentSelectionFailed(
                "No samples from random walk".to_string(),
            ));
        }

        // Get probabilities from samples
        let probs = results.get_probabilities();

        // Create lookup for candidates
        let candidate_map: HashMap<MessageId, &ParentCandidate> =
            tips.iter().map(|t| (t.message_id, t)).collect();

        // Sample without replacement
        let mut rng = StdRng::from_entropy();
        let mut selected = Vec::new();
        let mut available: Vec<_> = probs.into_iter().collect();

        while selected.len() < required && !available.is_empty() {
            // Normalize remaining probabilities
            let total: f64 = available.iter().map(|(_, p)| p).sum();
            if total <= 0.0 {
                break;
            }

            let threshold = rng.gen::<f64>() * total;
            let mut cumulative = 0.0;
            let mut selected_idx = None;

            for (idx, (_, prob)) in available.iter().enumerate() {
                cumulative += prob;
                if threshold < cumulative {
                    selected_idx = Some(idx);
                    break;
                }
            }

            if let Some(idx) = selected_idx {
                let (msg_id, _) = available.remove(idx);
                if let Some(&candidate) = candidate_map.get(&msg_id) {
                    selected.push(candidate.clone());
                }
            } else {
                // Fallback: take the last one
                if let Some((msg_id, _)) = available.pop() {
                    if let Some(&candidate) = candidate_map.get(&msg_id) {
                        selected.push(candidate.clone());
                    }
                }
            }
        }

        // If we don't have enough from walk results, supplement with top tips
        if selected.len() < required {
            let mut remaining_tips: Vec<_> = tips
                .iter()
                .filter(|t| !selected.iter().any(|s| s.message_id == t.message_id))
                .cloned()
                .collect();

            remaining_tips.sort_by(|a, b| b.reputation.total_cmp(&a.reputation));

            for tip in remaining_tips {
                if selected.len() >= required {
                    break;
                }
                selected.push(tip);
            }
        }

        if selected.len() < required {
            return Err(adic_types::AdicError::ParentSelectionFailed(format!(
                "Could only select {} parents, need {}",
                selected.len(),
                required
            )));
        }

        Ok(selected)
    }
}

#[cfg(test)]
mod tests {
    use adic_types::features::AxisPhi;

    use super::*;

    fn create_test_walk() -> MultiAxisRandomWalk {
        MultiAxisRandomWalk::new(
            WalkConfig::default(),
            WeightCalculator::new(1.0, 0.5, 1.0),
            vec![2, 2, 1],
            1.0,
            0.5,
        )
    }

    fn create_test_candidates() -> Vec<ParentCandidate> {
        (0..5)
            .map(|i| ParentCandidate {
                message_id: MessageId::new(&[i]),
                features: vec![
                    QpDigits::from_u64(i as u64 * 9, 3, 5),
                    QpDigits::from_u64(i as u64 * 9, 3, 5),
                    QpDigits::from_u64(i as u64 * 3, 3, 5),
                ],
                reputation: 1.0 + (i as f64 * 0.1),
                conflict_penalty: 0.0,
                weight: 0.0,
                axis_weights: HashMap::new(),
                age: 0.0,
            })
            .collect()
    }

    #[test]
    fn test_compute_initial_weights() {
        let walk = create_test_walk();
        let tips = create_test_candidates();

        let features = AdicFeatures::new(vec![
            AxisPhi::new(0, QpDigits::from_u64(0, 3, 5)),
            AxisPhi::new(1, QpDigits::from_u64(0, 3, 5)),
            AxisPhi::new(2, QpDigits::from_u64(0, 3, 5)),
        ]);

        let weights = walk.compute_initial_weights(&features, &tips);
        assert_eq!(weights.len(), 5);

        // All weights should be positive
        for (_, w) in &weights {
            assert!(*w > 0.0);
        }
    }

    #[test]
    fn test_sample_starting_tips() {
        let walk = create_test_walk();
        let weights = vec![
            (MessageId::new(&[0]), 1.0),
            (MessageId::new(&[1]), 2.0),
            (MessageId::new(&[2]), 3.0),
        ];

        let mut rng = StdRng::from_entropy();
        let selected = walk.sample_starting_tips(&weights, 2, &mut rng);

        assert_eq!(selected.len(), 2);
    }

    #[test]
    fn test_compute_transition_weight() {
        let walk = create_test_walk();

        let features = AdicFeatures::new(vec![
            AxisPhi::new(0, QpDigits::from_u64(0, 3, 5)),
            AxisPhi::new(1, QpDigits::from_u64(0, 3, 5)),
            AxisPhi::new(2, QpDigits::from_u64(0, 3, 5)),
        ]);

        let target_features = vec![
            QpDigits::from_u64(9, 3, 5), // Close on axis 0 (vp >= 2)
            QpDigits::from_u64(9, 3, 5), // Close on axis 1
            QpDigits::from_u64(3, 3, 5), // Close on axis 2 (vp >= 1)
        ];

        // Test with None (averaged proximity)
        let weight =
            walk.compute_transition_weight(&features, &target_features, 1.0, 0.0, 0.0, None);
        assert!(weight > 0.0);

        // Test with per-axis mode
        let weight_axis0 = walk.compute_transition_weight(
            &features,
            &target_features,
            1.0,
            0.0,
            0.0,
            Some(AxisId(0)),
        );
        assert!(weight_axis0 > 0.0);
    }

    #[test]
    fn test_select_from_results() {
        let walk = create_test_walk();
        let tips = create_test_candidates();

        let mut results = WalkResults::new();
        for tip in &tips {
            for _ in 0..((tip.reputation * 10.0) as u32) {
                *results.samples.entry(tip.message_id).or_insert(0) += 1;
            }
        }

        let selected = walk.select_parents_from_results(&results, &tips, 3);
        assert!(selected.is_ok());
        assert_eq!(selected.unwrap().len(), 4); // d+1 = 4
    }
}
