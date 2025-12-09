//! DAG Walker Types for True Multi-Step Random Walk
//!
//! Per ADIC Yellow Paper Section 3.2:
//! The MRW algorithm performs a multi-step random walk on the DAG,
//! accumulating visit counts to sample parent candidates.
//!
//! This module provides the walker state and configuration types
//! for the true random walk implementation.

use std::collections::{HashMap, HashSet};

use adic_types::MessageId;

/// Configuration for the random walk algorithm
#[derive(Debug, Clone)]
pub struct WalkConfig {
    /// Number of steps per walk (default: D* + 3 = 15)
    pub num_steps: u32,
    /// Number of parallel walkers (default: 3)
    pub num_walkers: u32,
    /// Probability of restart to a tip (default: 0.1)
    pub restart_prob: f64,
    /// Temperature for softmax normalization (default: 1.0)
    pub temperature: f64,
    /// Minimum weight threshold to consider a parent (default: 0.01)
    pub min_weight: f64,
}

impl Default for WalkConfig {
    fn default() -> Self {
        Self {
            num_steps: 15,     // D* + 3 where D* = 12
            num_walkers: 3,    // Multiple walkers for better coverage
            restart_prob: 0.1, // 10% chance to restart
            temperature: 1.0,  // Standard temperature
            min_weight: 0.01,  // Minimum weight threshold
        }
    }
}

impl WalkConfig {
    /// Create config from ADIC parameters
    pub fn from_params(
        depth_star: u32,
        walk_num_steps: Option<u32>,
        walk_num_walkers: Option<u32>,
    ) -> Self {
        Self {
            num_steps: walk_num_steps.unwrap_or(depth_star + 3),
            num_walkers: walk_num_walkers.unwrap_or(3),
            ..Default::default()
        }
    }

    /// Create config from full AdicParams
    pub fn from_adic_params(params: &adic_types::AdicParams) -> Self {
        Self {
            num_steps: params.walk_num_steps,
            num_walkers: params.walk_num_walkers,
            restart_prob: params.walk_restart_prob,
            temperature: params.walk_temperature,
            min_weight: 0.01, // Keep default min weight
        }
    }
}

/// State of a single DAG walker
#[derive(Debug, Clone)]
pub struct DagWalker {
    /// Current position in the DAG
    pub current: MessageId,
    /// Set of visited messages during this walk
    pub visited: HashSet<MessageId>,
    /// Accumulated visit counts (samples)
    pub samples: HashMap<MessageId, u32>,
    /// Total steps taken
    pub steps: u32,
    /// Walker ID for tracing
    pub walker_id: u32,
}

impl DagWalker {
    /// Create a new walker starting at the given position
    pub fn new(start: MessageId, walker_id: u32) -> Self {
        let mut visited = HashSet::new();
        visited.insert(start);

        let mut samples = HashMap::new();
        samples.insert(start, 1); // Count initial position

        Self {
            current: start,
            visited,
            samples,
            steps: 0,
            walker_id,
        }
    }

    /// Move to a new position and record the visit
    pub fn step_to(&mut self, next: MessageId) {
        self.current = next;
        self.visited.insert(next);
        *self.samples.entry(next).or_insert(0) += 1;
        self.steps += 1;
    }

    /// Reset walker to a new starting position (restart)
    pub fn restart(&mut self, new_start: MessageId) {
        self.current = new_start;
        self.visited.insert(new_start);
        *self.samples.entry(new_start).or_insert(0) += 1;
    }

    /// Get the total number of samples collected
    pub fn total_samples(&self) -> u32 {
        self.samples.values().sum()
    }

    /// Get top N sampled messages by visit count
    pub fn top_samples(&self, n: usize) -> Vec<(MessageId, u32)> {
        let mut sorted: Vec<_> = self.samples.iter().map(|(id, &cnt)| (*id, cnt)).collect();
        sorted.sort_by(|a, b| b.1.cmp(&a.1));
        sorted.into_iter().take(n).collect()
    }
}

/// Aggregated results from multiple walkers
#[derive(Debug, Clone)]
pub struct WalkResults {
    /// Combined visit counts from all walkers
    pub samples: HashMap<MessageId, u32>,
    /// Total steps taken across all walkers
    pub total_steps: u32,
    /// Number of restarts across all walkers
    pub total_restarts: u32,
    /// Per-axis visit counts (for axis-aware weighting)
    pub axis_samples: HashMap<u32, HashMap<MessageId, u32>>,
}

impl WalkResults {
    /// Create empty results
    pub fn new() -> Self {
        Self {
            samples: HashMap::new(),
            total_steps: 0,
            total_restarts: 0,
            axis_samples: HashMap::new(),
        }
    }

    /// Merge results from a walker
    pub fn merge_walker(&mut self, walker: &DagWalker) {
        for (msg_id, &count) in &walker.samples {
            *self.samples.entry(*msg_id).or_insert(0) += count;
        }
        self.total_steps += walker.steps;
    }

    /// Add a restart event
    pub fn add_restart(&mut self) {
        self.total_restarts += 1;
    }

    /// Record axis-specific sample
    pub fn record_axis_sample(&mut self, axis: u32, msg_id: MessageId) {
        *self
            .axis_samples
            .entry(axis)
            .or_default()
            .entry(msg_id)
            .or_insert(0) += 1;
    }

    /// Get weighted samples as probabilities
    pub fn get_probabilities(&self) -> HashMap<MessageId, f64> {
        let total: u32 = self.samples.values().sum();
        if total == 0 {
            return HashMap::new();
        }

        self.samples
            .iter()
            .map(|(id, &count)| (*id, count as f64 / total as f64))
            .collect()
    }

    /// Get top N candidates by sample count
    pub fn top_candidates(&self, n: usize) -> Vec<(MessageId, u32)> {
        let mut sorted: Vec<_> = self.samples.iter().map(|(id, &cnt)| (*id, cnt)).collect();
        sorted.sort_by(|a, b| b.1.cmp(&a.1));
        sorted.into_iter().take(n).collect()
    }
}

impl Default for WalkResults {
    fn default() -> Self {
        Self::new()
    }
}

/// Transition probability row for a message
#[derive(Debug, Clone)]
pub struct TransitionRow {
    /// Source message
    pub from: MessageId,
    /// Target messages with their transition weights
    pub targets: Vec<(MessageId, f64)>,
}

impl TransitionRow {
    /// Create a new transition row
    pub fn new(from: MessageId) -> Self {
        Self {
            from,
            targets: Vec::new(),
        }
    }

    /// Add a transition target with weight
    pub fn add_target(&mut self, target: MessageId, weight: f64) {
        self.targets.push((target, weight));
    }

    /// Normalize weights to probabilities using softmax
    pub fn normalize(&mut self, temperature: f64) {
        if self.targets.is_empty() {
            return;
        }

        // Find max for numerical stability
        let max_weight = self
            .targets
            .iter()
            .map(|(_, w)| *w)
            .fold(f64::NEG_INFINITY, f64::max);

        // Apply softmax: exp((w - max) / T) / sum
        let exp_weights: Vec<f64> = self
            .targets
            .iter()
            .map(|(_, w)| ((w - max_weight) / temperature).exp())
            .collect();

        let sum: f64 = exp_weights.iter().sum();

        if sum > 0.0 {
            for (i, (_, prob)) in self.targets.iter_mut().enumerate() {
                *prob = exp_weights[i] / sum;
            }
        }
    }

    /// Sample a target according to the probability distribution
    pub fn sample(&self, rng: &mut impl rand::Rng) -> Option<MessageId> {
        if self.targets.is_empty() {
            return None;
        }

        let mut cumulative = 0.0;
        let threshold = rng.gen::<f64>();

        for (target, prob) in &self.targets {
            cumulative += prob;
            if threshold < cumulative {
                return Some(*target);
            }
        }

        // Fallback to last target (handles floating point rounding)
        self.targets.last().map(|(id, _)| *id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_walker_creation() {
        let start = MessageId::new(b"start");
        let walker = DagWalker::new(start, 0);

        assert_eq!(walker.current, start);
        assert!(walker.visited.contains(&start));
        assert_eq!(walker.samples.get(&start), Some(&1));
        assert_eq!(walker.steps, 0);
    }

    #[test]
    fn test_walker_step() {
        let start = MessageId::new(b"start");
        let next = MessageId::new(b"next");
        let mut walker = DagWalker::new(start, 0);

        walker.step_to(next);

        assert_eq!(walker.current, next);
        assert!(walker.visited.contains(&next));
        assert_eq!(walker.samples.get(&next), Some(&1));
        assert_eq!(walker.steps, 1);
    }

    #[test]
    fn test_walker_restart() {
        let start = MessageId::new(b"start");
        let restart_pos = MessageId::new(b"restart");
        let mut walker = DagWalker::new(start, 0);

        walker.restart(restart_pos);

        assert_eq!(walker.current, restart_pos);
        assert_eq!(walker.samples.get(&restart_pos), Some(&1));
    }

    #[test]
    fn test_walk_results_merge() {
        let msg1 = MessageId::new(b"msg1");
        let msg2 = MessageId::new(b"msg2");

        let mut walker1 = DagWalker::new(msg1, 0);
        walker1.step_to(msg2);
        walker1.step_to(msg1);

        let mut walker2 = DagWalker::new(msg2, 1);
        walker2.step_to(msg1);

        let mut results = WalkResults::new();
        results.merge_walker(&walker1);
        results.merge_walker(&walker2);

        // msg1: 2 (initial) + 1 (step) + 1 (from walker2) = 4
        // But actually: walker1 has msg1=2 (initial + step back), msg2=1
        // walker2 has msg2=1 (initial), msg1=1 (step)
        // Total: msg1=3, msg2=2
        assert_eq!(results.samples.get(&msg1), Some(&3));
        assert_eq!(results.samples.get(&msg2), Some(&2));
    }

    #[test]
    fn test_transition_row_normalize() {
        let from = MessageId::new(b"from");
        let target1 = MessageId::new(b"t1");
        let target2 = MessageId::new(b"t2");

        let mut row = TransitionRow::new(from);
        row.add_target(target1, 1.0);
        row.add_target(target2, 1.0);
        row.normalize(1.0);

        // Equal weights should give equal probabilities
        let prob1 = row.targets.iter().find(|(id, _)| *id == target1).unwrap().1;
        let prob2 = row.targets.iter().find(|(id, _)| *id == target2).unwrap().1;

        assert!((prob1 - 0.5).abs() < 0.01);
        assert!((prob2 - 0.5).abs() < 0.01);
    }

    #[test]
    fn test_walk_config_default() {
        let config = WalkConfig::default();
        assert_eq!(config.num_steps, 15);
        assert_eq!(config.num_walkers, 3);
        assert!((config.restart_prob - 0.1).abs() < 0.001);
    }
}
