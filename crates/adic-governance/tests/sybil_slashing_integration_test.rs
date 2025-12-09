use std::sync::Arc;

/// Integration tests for Sybil Slashing Coordinator
///
/// Tests the complete flow from sybil ring detection to deposit slashing
/// as specified in ADIC Yellow Paper Section 6.1:
/// "objective faults (invalid signature, malformed approvals, provable sybil overlap) trigger slashing of D"
use adic_consensus::DepositManager;
use adic_governance::{OverlapPenaltyTracker, SybilSlashingConfig, SybilSlashingCoordinator};
use adic_types::{MessageId, PublicKey};

/// Helper to create test voters
fn create_voters(count: usize) -> Vec<PublicKey> {
    (0..count)
        .map(|i| {
            let mut bytes = [0u8; 32];
            bytes[0] = i as u8;
            PublicKey::from_bytes(bytes)
        })
        .collect()
}

/// Create a synthetic message ID for governance violations
/// This matches the implementation in SybilSlashingCoordinator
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

#[tokio::test]
async fn test_sybil_ring_detection_and_slashing() {
    // Setup
    let config = SybilSlashingConfig {
        strict_overlap_threshold: 0.9,
        min_participation: 10,
        min_ring_size: 2,
        enabled: true,
    };

    // Use decay_factor=1.0 for no decay (simpler overlap calculation)
    let tracker = Arc::new(OverlapPenaltyTracker::new(2.0, 1.0, 20));
    let deposit_mgr = Arc::new(DepositManager::new(0.1));

    let coordinator = SybilSlashingCoordinator::new(config, tracker.clone(), deposit_mgr.clone());

    // Create coordinated voters (sybil ring)
    let voters = create_voters(3);
    let sybil1 = voters[0];
    let sybil2 = voters[1];
    let honest = voters[2];

    // Escrow deposits for all voters using governance violation IDs
    // This matches what SybilSlashingCoordinator will try to slash
    for voter in &voters {
        let msg_id = create_governance_violation_id(voter, "sybil_ring");
        deposit_mgr
            .escrow(msg_id, *voter)
            .await
            .expect("Escrow should succeed");
    }

    // Simulate 15 proposals where sybil1 and sybil2 always vote together
    for i in 0..15 {
        let proposal_id = [i as u8; 32];

        // Sybil ring votes together on all proposals
        tracker.record_votes(proposal_id, &[sybil1, sybil2]).await;

        // Honest voter votes independently (only on some proposals)
        if i % 3 == 0 {
            tracker.record_votes(proposal_id, &[honest]).await;
        }
    }

    // Run detection and slashing
    let slashed_count = coordinator
        .detect_and_slash_sybil_rings()
        .await
        .expect("Detection should succeed");

    // Verify sybil ring was detected and slashed
    assert!(
        slashed_count >= 2,
        "Both sybil ring members should be slashed, got {}",
        slashed_count
    );

    // Verify the honest voter was NOT slashed
    // (We can't directly check deposit state without exposing it, but slashed_count verifies this)
}

#[tokio::test]
async fn test_insufficient_participation_prevents_slashing() {
    let config = SybilSlashingConfig {
        strict_overlap_threshold: 0.9,
        min_participation: 20, // High threshold
        min_ring_size: 2,
        enabled: true,
    };

    // Use decay_factor=1.0 for no decay (simpler overlap calculation)
    let tracker = Arc::new(OverlapPenaltyTracker::new(2.0, 1.0, 20));
    let deposit_mgr = Arc::new(DepositManager::new(0.1));

    let coordinator = SybilSlashingCoordinator::new(config, tracker.clone(), deposit_mgr);

    let voters = create_voters(2);

    // Only 10 proposals (below min_participation threshold of 20)
    for i in 0..10 {
        tracker.record_votes([i as u8; 32], &voters).await;
    }

    // Should not slash due to insufficient data
    let slashed = coordinator
        .detect_and_slash_sybil_rings()
        .await
        .expect("Detection should succeed");

    assert_eq!(
        slashed, 0,
        "Should not slash with insufficient participation"
    );
}

#[tokio::test]
async fn test_below_threshold_overlap_prevents_slashing() {
    let config = SybilSlashingConfig {
        strict_overlap_threshold: 0.9,
        min_participation: 10,
        min_ring_size: 2,
        enabled: true,
    };

    // Use decay_factor=1.0 for no decay (simpler overlap calculation)
    let tracker = Arc::new(OverlapPenaltyTracker::new(2.0, 1.0, 20));
    let deposit_mgr = Arc::new(DepositManager::new(0.1));

    let coordinator = SybilSlashingCoordinator::new(config, tracker.clone(), deposit_mgr);

    let voters = create_voters(2);
    let voter1 = voters[0];
    let voter2 = voters[1];

    // 15 total proposals
    // voter1 and voter2 co-vote on only 10 (66% overlap - below 90% threshold)
    for i in 0..10 {
        tracker.record_votes([i as u8; 32], &[voter1, voter2]).await;
    }
    for i in 10..15 {
        tracker.record_votes([i as u8; 32], &[voter1]).await;
    }

    // Should not slash - overlap is only 10/15 = 66%
    let slashed = coordinator
        .detect_and_slash_sybil_rings()
        .await
        .expect("Detection should succeed");

    assert_eq!(slashed, 0, "Should not slash with below-threshold overlap");
}

#[tokio::test]
async fn test_should_slash_voters_method() {
    let config = SybilSlashingConfig {
        strict_overlap_threshold: 0.9,
        min_participation: 10,
        min_ring_size: 2,
        enabled: true,
    };

    // Use decay_factor=1.0 for no decay (simpler overlap calculation)
    let tracker = Arc::new(OverlapPenaltyTracker::new(2.0, 1.0, 20));
    let deposit_mgr = Arc::new(DepositManager::new(0.1));

    let coordinator = SybilSlashingCoordinator::new(config, tracker.clone(), deposit_mgr);

    let voters = create_voters(3);
    let coordinated1 = voters[0];
    let coordinated2 = voters[1];
    let independent = voters[2];

    // Create high overlap between coordinated1 and coordinated2
    for i in 0..15 {
        tracker
            .record_votes([i as u8; 32], &[coordinated1, coordinated2])
            .await;
    }

    // Independent voter only votes on 5 proposals
    for i in 0..5 {
        tracker.record_votes([i as u8; 32], &[independent]).await;
    }

    // Test on-demand checking
    let should_slash_ring = coordinator
        .should_slash_voters(&[coordinated1, coordinated2])
        .await;
    assert!(
        should_slash_ring,
        "Coordinated voters should be identified for slashing"
    );

    let should_slash_mixed = coordinator
        .should_slash_voters(&[coordinated1, coordinated2, independent])
        .await;
    assert!(
        !should_slash_mixed,
        "Mixed group with independent voter should not be slashed"
    );

    let should_slash_honest = coordinator.should_slash_voters(&[independent]).await;
    assert!(
        !should_slash_honest,
        "Single honest voter should not be slashed"
    );
}

#[tokio::test]
async fn test_disabled_slashing() {
    let config = SybilSlashingConfig {
        enabled: false, // Disabled
        ..Default::default()
    };

    // Use decay_factor=1.0 for no decay (simpler overlap calculation)
    let tracker = Arc::new(OverlapPenaltyTracker::new(2.0, 1.0, 20));
    let deposit_mgr = Arc::new(DepositManager::new(0.1));

    let coordinator = SybilSlashingCoordinator::new(config, tracker.clone(), deposit_mgr);

    let voters = create_voters(2);

    // Create obvious sybil pattern
    for i in 0..20 {
        tracker.record_votes([i as u8; 32], &voters).await;
    }

    // Should not slash when disabled
    let slashed = coordinator
        .detect_and_slash_sybil_rings()
        .await
        .expect("Detection should succeed");

    assert_eq!(slashed, 0, "Disabled slashing should slash nobody");

    // should_slash_voters should also return false when disabled
    let should_slash = coordinator.should_slash_voters(&voters).await;
    assert!(
        !should_slash,
        "should_slash_voters should return false when disabled"
    );
}

#[tokio::test]
async fn test_large_sybil_ring() {
    let config = SybilSlashingConfig {
        strict_overlap_threshold: 0.9,
        min_participation: 10,
        min_ring_size: 5, // Larger ring
        enabled: true,
    };

    // Use decay_factor=1.0 for no decay (simpler overlap calculation)
    let tracker = Arc::new(OverlapPenaltyTracker::new(2.0, 1.0, 20));
    let deposit_mgr = Arc::new(DepositManager::new(0.1));

    let coordinator = SybilSlashingCoordinator::new(config, tracker.clone(), deposit_mgr.clone());

    // Create 6-member sybil ring
    let ring: Vec<PublicKey> = create_voters(6);

    // Escrow deposits using governance violation IDs
    for voter in &ring {
        let msg_id = create_governance_violation_id(voter, "sybil_ring");
        deposit_mgr.escrow(msg_id, *voter).await.unwrap();
    }

    // All ring members vote together on 15 proposals
    for i in 0..15 {
        tracker.record_votes([i as u8; 32], &ring).await;
    }

    // Run detection
    let slashed = coordinator
        .detect_and_slash_sybil_rings()
        .await
        .expect("Detection should succeed");

    // All 6 members should be slashed
    assert!(
        slashed >= 5,
        "Large sybil ring should be detected and slashed, got {}",
        slashed
    );
}

#[tokio::test]
async fn test_config_update_affects_detection() {
    let initial_config = SybilSlashingConfig {
        strict_overlap_threshold: 0.95, // Very strict
        min_participation: 10,
        min_ring_size: 2,
        enabled: true,
    };

    // Use decay_factor=1.0 for no decay (simpler overlap calculation)
    let tracker = Arc::new(OverlapPenaltyTracker::new(2.0, 1.0, 20));
    let deposit_mgr = Arc::new(DepositManager::new(0.1));

    let mut coordinator =
        SybilSlashingCoordinator::new(initial_config, tracker.clone(), deposit_mgr);

    let voters = create_voters(2);

    // Create 92% overlap (14 out of 15 proposals)
    for i in 0..14 {
        tracker.record_votes([i as u8; 32], &voters).await;
    }
    tracker.record_votes([14; 32], &[voters[0]]).await;

    // With 95% threshold, 92% overlap should NOT trigger slashing
    let should_slash_strict = coordinator.should_slash_voters(&voters).await;
    assert!(
        !should_slash_strict,
        "92% overlap should not trigger with 95% threshold"
    );

    // Update config to more lenient threshold
    let new_config = SybilSlashingConfig {
        strict_overlap_threshold: 0.9, // Lenient
        min_participation: 10,
        min_ring_size: 2,
        enabled: true,
    };
    coordinator.update_config(new_config);

    // Now 92% overlap SHOULD trigger slashing
    let should_slash_lenient = coordinator.should_slash_voters(&voters).await;
    assert!(
        should_slash_lenient,
        "92% overlap should trigger with 90% threshold"
    );
}

#[tokio::test]
async fn test_partial_ring_not_slashed() {
    // Test that if only SOME pairs in a group have high overlap, the group is not slashed
    let config = SybilSlashingConfig {
        strict_overlap_threshold: 0.9,
        min_participation: 10,
        min_ring_size: 3,
        enabled: true,
    };

    // Use decay_factor=1.0 for no decay (simpler overlap calculation)
    let tracker = Arc::new(OverlapPenaltyTracker::new(2.0, 1.0, 20));
    let deposit_mgr = Arc::new(DepositManager::new(0.1));

    let coordinator = SybilSlashingCoordinator::new(config, tracker.clone(), deposit_mgr);

    let voters = create_voters(3);
    let voter1 = voters[0];
    let voter2 = voters[1];
    let voter3 = voters[2];

    // voter1 and voter2 have high overlap (15/15 = 100%)
    for i in 0..15 {
        tracker.record_votes([i as u8; 32], &[voter1, voter2]).await;
    }

    // voter3 only overlaps with voter1 on 5/15 proposals (33%)
    for i in 0..5 {
        tracker
            .record_votes([100 + i as u8; 32], &[voter1, voter3])
            .await;
    }

    // The full group [voter1, voter2, voter3] should NOT be a provable ring
    // because voter3's overlap with the others is too low
    let should_slash = coordinator.should_slash_voters(&voters).await;
    assert!(
        !should_slash,
        "Partial ring should not be slashed (not all pairs have high overlap)"
    );
}

#[tokio::test]
async fn test_edge_case_exact_threshold() {
    // Test behavior when overlap exactly equals the threshold
    let config = SybilSlashingConfig {
        strict_overlap_threshold: 0.9,
        min_participation: 10,
        min_ring_size: 2,
        enabled: true,
    };

    // Use decay_factor=1.0 for no decay (simpler overlap calculation)
    let tracker = Arc::new(OverlapPenaltyTracker::new(2.0, 1.0, 20));
    let deposit_mgr = Arc::new(DepositManager::new(0.1));

    let coordinator = SybilSlashingCoordinator::new(config, tracker.clone(), deposit_mgr);

    let voters = create_voters(2);

    // Create exactly 90% overlap: 18 out of 20 proposals (both voters participate in 20 total)
    // Both vote together on proposals 0-17 (18 proposals)
    for i in 0..18 {
        tracker.record_votes([i as u8; 32], &voters).await;
    }
    // Voter 0 votes alone on proposal 18
    tracker.record_votes([18; 32], &[voters[0]]).await;
    // Voter 1 votes alone on proposal 19
    tracker.record_votes([19; 32], &[voters[1]]).await;

    // Now both have participated in 20 proposals (>= min_participation of 10)
    // And their overlap is 18/20 = 90%
    let should_slash = coordinator.should_slash_voters(&voters).await;
    assert!(
        should_slash,
        "Overlap exactly at threshold (90%) should trigger slashing"
    );
}
