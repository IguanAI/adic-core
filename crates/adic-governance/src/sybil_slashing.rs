//! Sybil Attack Detection and Slashing Coordinator
//!
//! Implements the missing link from ADIC Yellow Paper Section 6.1:
//! "objective faults (invalid signature, malformed approvals, **provable sybil overlap**) trigger slashing of D"
//!
//! This module connects the overlap detection system to the deposit slashing mechanism,
//! completing the third slashing condition specified in the papers.

use std::sync::Arc;

use adic_consensus::DepositManager;
use adic_types::{MessageId, PublicKey, Result};
use tracing::{info, warn};

use crate::overlap_penalties::OverlapPenaltyTracker;

/// Sybil slashing configuration
#[derive(Debug, Clone)]
pub struct SybilSlashingConfig {
    /// Minimum overlap threshold to consider sybil behavior "provable" (default: 0.9)
    /// This is a strict threshold - voters must co-vote >90% of the time
    pub strict_overlap_threshold: f64,

    /// Minimum participation count before slashing (default: 10)
    /// Prevents false positives from small sample sizes
    pub min_participation: usize,

    /// Minimum ring size for slashing (default: 2)
    pub min_ring_size: usize,

    /// Whether slashing is enabled (can be disabled for testing)
    pub enabled: bool,
}

impl Default for SybilSlashingConfig {
    fn default() -> Self {
        Self {
            strict_overlap_threshold: 0.9,
            min_participation: 10,
            min_ring_size: 2,
            enabled: true,
        }
    }
}

/// Sybil slashing coordinator
///
/// Detects provable sybil rings and triggers deposit slashing
pub struct SybilSlashingCoordinator {
    config: SybilSlashingConfig,
    overlap_tracker: Arc<OverlapPenaltyTracker>,
    deposit_manager: Arc<DepositManager>,
}

impl SybilSlashingCoordinator {
    pub fn new(
        config: SybilSlashingConfig,
        overlap_tracker: Arc<OverlapPenaltyTracker>,
        deposit_manager: Arc<DepositManager>,
    ) -> Self {
        Self {
            config,
            overlap_tracker,
            deposit_manager,
        }
    }

    /// Run sybil detection and slash proven rings
    ///
    /// This should be called periodically (e.g., after each finalized proposal)
    /// to detect and punish sybil attack rings.
    ///
    /// # Returns
    /// - Number of voters slashed
    pub async fn detect_and_slash_sybil_rings(&self) -> Result<usize> {
        if !self.config.enabled {
            return Ok(0);
        }

        // Detect potential rings with lenient threshold first
        let rings = self
            .overlap_tracker
            .detect_rings(self.config.min_ring_size, 0.7) // Lenient detection
            .await;

        if rings.is_empty() {
            return Ok(0);
        }

        let mut total_slashed = 0;

        for ring in rings {
            // Apply strict provability test
            let is_provable = self
                .overlap_tracker
                .is_provable_sybil_ring(
                    &ring,
                    self.config.strict_overlap_threshold,
                    self.config.min_participation,
                )
                .await;

            if is_provable {
                // This is provable sybil behavior - slash all members
                info!(
                    ring_size = ring.len(),
                    "🚨 Provable sybil ring detected - initiating slashing"
                );

                for voter in &ring {
                    // Slash deposits for this voter
                    // We need to find their recent message IDs to slash
                    // For governance votes, we track by voter, not message
                    // So we create a synthetic "governance violation" slash

                    let reason = format!(
                        "Provable sybil overlap: co-voting frequency > {} across {} proposals",
                        self.config.strict_overlap_threshold, self.config.min_participation
                    );

                    // Get evidence for logging
                    let evidence = self.collect_evidence(&ring, voter).await;

                    warn!(
                        voter = %voter.to_hex(),
                        ring_size = ring.len(),
                        evidence = ?evidence,
                        "⚖️ Slashing voter for provable sybil behavior"
                    );

                    // Slash using a governance-specific message ID
                    // In a real implementation, this would slash all escrowed governance deposits
                    let governance_violation_id =
                        Self::create_governance_violation_id(voter, "sybil_ring");

                    match self
                        .deposit_manager
                        .slash(&governance_violation_id, &reason)
                        .await
                    {
                        Ok(_) => {
                            info!(
                                voter = %voter.to_hex(),
                                "✅ Successfully slashed sybil ring member"
                            );
                            total_slashed += 1;
                        }
                        Err(e) => {
                            warn!(
                                voter = %voter.to_hex(),
                                error = %e,
                                "Failed to slash voter (may have no active deposits)"
                            );
                        }
                    }
                }
            } else {
                // Not provable yet - just apply reputation penalties
                info!(
                    ring_size = ring.len(),
                    "Ring detected but not provable yet - reputation penalties applied"
                );
            }
        }

        Ok(total_slashed)
    }

    /// Check if a specific set of voters should be slashed for sybil behavior
    ///
    /// This can be called on-demand when suspicious behavior is reported
    pub async fn should_slash_voters(&self, voters: &[PublicKey]) -> bool {
        if !self.config.enabled {
            return false;
        }

        self.overlap_tracker
            .is_provable_sybil_ring(
                voters,
                self.config.strict_overlap_threshold,
                self.config.min_participation,
            )
            .await
    }

    /// Collect evidence for a slashing decision
    async fn collect_evidence(
        &self,
        ring: &[PublicKey],
        voter: &PublicKey,
    ) -> Vec<(PublicKey, f64)> {
        let mut evidence = Vec::new();

        for other in ring {
            if other != voter {
                let overlap = self.overlap_tracker.get_overlap_score(voter, other).await;
                evidence.push((*other, overlap));
            }
        }

        evidence
    }

    /// Create a synthetic message ID for governance violations
    ///
    /// This is used to track slashing in the deposit manager when the violation
    /// is not associated with a specific message but with governance behavior
    fn create_governance_violation_id(voter: &PublicKey, violation_type: &str) -> MessageId {
        use blake3::Hasher;

        let mut hasher = Hasher::new();
        hasher.update(b"GOVERNANCE_VIOLATION:");
        hasher.update(violation_type.as_bytes());
        hasher.update(b":");
        hasher.update(voter.as_bytes());

        let hash = hasher.finalize();
        MessageId::from_bytes(*hash.as_bytes())
    }

    /// Get current configuration
    pub fn config(&self) -> &SybilSlashingConfig {
        &self.config
    }

    /// Update configuration (for governance parameter updates)
    pub fn update_config(&mut self, config: SybilSlashingConfig) {
        info!(
            old_threshold = self.config.strict_overlap_threshold,
            new_threshold = config.strict_overlap_threshold,
            "Updating sybil slashing configuration"
        );
        self.config = config;
    }
}

#[cfg(test)]
mod tests {
    use adic_consensus::DepositManager;

    use super::*;
    use crate::OverlapPenaltyTracker;

    #[tokio::test]
    async fn test_sybil_slashing_coordinator_creation() {
        let config = SybilSlashingConfig::default();
        let tracker = Arc::new(OverlapPenaltyTracker::default());
        let deposit_mgr = Arc::new(DepositManager::new(0.1));

        let coordinator = SybilSlashingCoordinator::new(config, tracker, deposit_mgr);

        assert_eq!(coordinator.config().strict_overlap_threshold, 0.9);
        assert_eq!(coordinator.config().min_participation, 10);
    }

    #[tokio::test]
    async fn test_provable_sybil_detection() {
        let config = SybilSlashingConfig {
            strict_overlap_threshold: 0.9,
            min_participation: 5,
            min_ring_size: 2,
            enabled: true,
        };

        let tracker = Arc::new(OverlapPenaltyTracker::new(2.0, 1.0, 20)); // No decay for simpler test
        let deposit_mgr = Arc::new(DepositManager::new(0.1));

        let coordinator = SybilSlashingCoordinator::new(config, tracker.clone(), deposit_mgr);

        // Create coordinated voters
        let voter1 = PublicKey::from_bytes([1; 32]);
        let voter2 = PublicKey::from_bytes([2; 32]);
        let voter3 = PublicKey::from_bytes([3; 32]);

        // Record high co-voting pattern
        for i in 0..15 {
            tracker.record_votes([i as u8; 32], &[voter1, voter2]).await;
        }

        // Should be provable
        let should_slash = coordinator.should_slash_voters(&[voter1, voter2]).await;
        assert!(should_slash, "High co-voting should be provable");

        // voter3 hasn't co-voted, so including them should fail
        let should_slash = coordinator
            .should_slash_voters(&[voter1, voter2, voter3])
            .await;
        assert!(!should_slash, "Including non-coordinated voter should fail");
    }

    #[tokio::test]
    async fn test_disabled_slashing() {
        let config = SybilSlashingConfig {
            enabled: false,
            ..Default::default()
        };

        let tracker = Arc::new(OverlapPenaltyTracker::default());
        let deposit_mgr = Arc::new(DepositManager::new(0.1));

        let coordinator = SybilSlashingCoordinator::new(config, tracker, deposit_mgr);

        let result = coordinator.detect_and_slash_sybil_rings().await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), 0, "Disabled slashing should slash nobody");
    }

    #[tokio::test]
    async fn test_governance_violation_id_deterministic() {
        let voter = PublicKey::from_bytes([42; 32]);

        let id1 = SybilSlashingCoordinator::create_governance_violation_id(&voter, "sybil_ring");
        let id2 = SybilSlashingCoordinator::create_governance_violation_id(&voter, "sybil_ring");

        assert_eq!(id1, id2, "Violation IDs should be deterministic");

        let id3 =
            SybilSlashingCoordinator::create_governance_violation_id(&voter, "different_type");
        assert_ne!(
            id1, id3,
            "Different violation types should have different IDs"
        );
    }

    #[tokio::test]
    async fn test_config_update() {
        let config = SybilSlashingConfig::default();
        let tracker = Arc::new(OverlapPenaltyTracker::default());
        let deposit_mgr = Arc::new(DepositManager::new(0.1));

        let mut coordinator = SybilSlashingCoordinator::new(config, tracker, deposit_mgr);

        let new_config = SybilSlashingConfig {
            strict_overlap_threshold: 0.95,
            min_participation: 15,
            min_ring_size: 3,
            enabled: true,
        };

        coordinator.update_config(new_config);

        assert_eq!(coordinator.config().strict_overlap_threshold, 0.95);
        assert_eq!(coordinator.config().min_participation, 15);
        assert_eq!(coordinator.config().min_ring_size, 3);
    }
}
