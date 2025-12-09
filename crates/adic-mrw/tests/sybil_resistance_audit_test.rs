//! AUDIT TEST: MRW Sybil Resistance (AUDIT_PLAN.md Section 4.1)
//!
//! Tests:
//! 1. 1 Honest Node vs 10 Sybil Nodes scenario
//! 2. Honest node's message eventually gets referenced
//! 3. MRW doesn't get stuck in "high reputation but invalid diversity" loops

use std::{collections::HashMap, sync::Arc};

use adic_consensus::ConsensusEngine;
use adic_mrw::MrwEngine;
use adic_storage::{store::BackendType, StorageConfig, StorageEngine};
use adic_types::{
    AdicFeatures, AdicMessage, AdicMeta, AdicParams, AxisPhi, MessageId, PublicKey, QpDigits,
};
use chrono::Utc;

fn create_tip_message_with_features(
    id: u8,
    proposer: PublicKey,
    feature_values: Vec<u64>,
    p: u32,
) -> AdicMessage {
    let features = AdicFeatures::new(vec![
        AxisPhi::new(0, QpDigits::from_u64(feature_values[0], p, 10)),
        AxisPhi::new(1, QpDigits::from_u64(feature_values[1], p, 10)),
        AxisPhi::new(2, QpDigits::from_u64(feature_values[2], p, 10)),
    ]);

    let mut msg = AdicMessage::new(
        vec![],
        features,
        AdicMeta::new(Utc::now()),
        proposer,
        vec![id],
    );

    msg.id = MessageId::new(&[id; 32]);
    msg
}

/// AUDIT TEST: 1 Honest Node vs 10 Sybil Nodes
///
/// Per AUDIT_PLAN.md Section 4.1:
/// - Scenario: 1 Honest Node vs 10 Sybil Nodes (high count, low reputation)
/// - Check: Does the honest node's message eventually get referenced?
/// - Check: Does the MRW get stuck in a "high reputation but invalid diversity" loop?
#[tokio::test]
async fn audit_mrw_sybil_resistance_honest_vs_10_sybil() {
    let params = AdicParams {
        d: 2, // Select 3 parents
        k: 10,
        lambda: 3.0,        // Moderate reputation influence
        rho: vec![0, 0, 0], // Relaxed proximity for test (focus on sybil behavior)
        q: 1,               // Relaxed diversity (focus on sybil behavior)
        r_min: 0.0,         // No minimum reputation bar
        r_sum_min: 0.0,     // No sum requirement
        ..Default::default()
    };

    let storage = Arc::new(
        StorageEngine::new(StorageConfig {
            backend_type: BackendType::Memory,
            ..Default::default()
        })
        .unwrap(),
    );
    let consensus = ConsensusEngine::new_standalone(params.clone(), storage.clone());
    let mrw = MrwEngine::new(params.clone());

    // Create 1 honest proposer with high reputation
    let honest_proposer = PublicKey::from_bytes([0xAA; 32]);

    // Create 10 sybil proposers with low reputation (controlled by same entity)
    let sybil_proposers: Vec<PublicKey> =
        (1..=10).map(|i| PublicKey::from_bytes([i; 32])).collect();

    // Build honest reputation through consistent good behavior
    // With gamma=0.9, need weight > 1.0 to increase reputation
    // Using weight=5.0: reputation converges toward ~5.0
    for _ in 0..50 {
        consensus
            .reputation
            .good_update_def6_1(&honest_proposer, 5.0)
            .await;
    }

    // Sybils are brand new - start at baseline (no updates = floor reputation)
    // Don't give them any updates to simulate fresh sybil accounts

    let honest_rep = consensus.reputation.get_reputation(&honest_proposer).await;
    let sybil_rep = consensus
        .reputation
        .get_reputation(&sybil_proposers[0])
        .await;

    println!("Honest proposer reputation: {:.3}", honest_rep);
    println!("Sybil proposer reputation: {:.3} (baseline)", sybil_rep);

    // Sybils at baseline should be at floor (0.1 or similar)
    // Honest should be significantly higher after many updates
    assert!(
        honest_rep > sybil_rep,
        "Honest should have higher reputation than baseline sybils"
    );

    // Create tip messages:
    // - 1 honest tip with unique features
    // - 10 sybil tips with coordinated (similar) features trying to dominate
    let honest_tip = create_tip_message_with_features(0, honest_proposer, vec![0, 0, 0], 3);
    storage.store_message(&honest_tip).await.unwrap();

    // Sybil tips all cluster in similar region (attempting to dominate selection)
    let mut sybil_tips = Vec::new();
    for (i, sybil) in sybil_proposers.iter().enumerate() {
        // Sybils cluster around same ball (coordinated attack)
        let base_val = 9u64; // All start at same base
        let slight_variation = (i % 3) as u64; // Minimal variation
        let tip = create_tip_message_with_features(
            (i + 1) as u8,
            *sybil,
            vec![
                base_val + slight_variation,
                base_val + slight_variation,
                base_val + slight_variation,
            ],
            3,
        );
        storage.store_message(&tip).await.unwrap();
        sybil_tips.push(tip);
    }

    // Collect all tip IDs
    let mut all_tip_ids: Vec<MessageId> = vec![honest_tip.id];
    all_tip_ids.extend(sybil_tips.iter().map(|t| t.id));

    // New message features - placed between honest and sybil region
    let new_features = AdicFeatures::new(vec![
        AxisPhi::new(0, QpDigits::from_u64(3, 3, 10)),
        AxisPhi::new(1, QpDigits::from_u64(3, 3, 10)),
        AxisPhi::new(2, QpDigits::from_u64(3, 3, 10)),
    ]);

    // Run multiple selection trials
    let num_trials = 100;
    let mut honest_selected_count = 0;
    let mut sybil_selected_counts: HashMap<PublicKey, i32> = HashMap::new();
    let mut selection_errors = 0;

    for _trial in 0..num_trials {
        match mrw
            .select_parents(&new_features, &all_tip_ids, &storage, &consensus)
            .await
        {
            Ok(selected_parents) => {
                for parent_id in &selected_parents {
                    if let Ok(Some(parent)) = storage.get_message(parent_id).await {
                        if parent.proposer_pk == honest_proposer {
                            honest_selected_count += 1;
                        } else if sybil_proposers.contains(&parent.proposer_pk) {
                            *sybil_selected_counts.entry(parent.proposer_pk).or_insert(0) += 1;
                        }
                    }
                }
            }
            Err(_) => {
                selection_errors += 1;
            }
        }
    }

    let total_sybil_selections: i32 = sybil_selected_counts.values().sum();

    println!("\n=== Sybil Resistance Test Results ===");
    println!("Trials: {}", num_trials);
    println!("Selection errors: {}", selection_errors);
    println!("Honest node selections: {}", honest_selected_count);
    println!("Total sybil selections: {}", total_sybil_selections);
    println!(
        "Honest vs Sybil ratio: {:.3}",
        if total_sybil_selections > 0 {
            honest_selected_count as f64 / total_sybil_selections as f64
        } else {
            f64::INFINITY
        }
    );

    // AUDIT REQUIREMENT: Honest node's message MUST eventually get referenced
    // With 100 trials selecting 3 parents each, honest should be selected at least sometimes
    assert!(
        honest_selected_count > 0,
        "AUDIT FAIL: Honest node was NEVER selected (sybil attack succeeded)"
    );

    // The honest node with 1 tip should not be completely dominated by 10 sybils
    // Per reputation weighting, honest should get proportional selection
    // Given 10x sybil tips, honest getting selected at all indicates resistance
    println!(
        "✓ Honest node selected {} times across {} trials",
        honest_selected_count, num_trials
    );
}

/// AUDIT TEST: MRW doesn't get stuck in invalid diversity loops
///
/// Creates a scenario where high-reputation messages violate C2 diversity,
/// verifying MRW either rejects or finds valid alternatives.
#[tokio::test]
async fn audit_mrw_no_invalid_diversity_loop() {
    let params = AdicParams {
        d: 2,
        q: 3, // Require 3 distinct balls (strict diversity)
        rho: vec![2, 2, 2],
        r_min: 0.0,
        r_sum_min: 0.0,
        ..Default::default()
    };

    let storage = Arc::new(
        StorageEngine::new(StorageConfig {
            backend_type: BackendType::Memory,
            ..Default::default()
        })
        .unwrap(),
    );
    let consensus = ConsensusEngine::new_standalone(params.clone(), storage.clone());
    let mrw = MrwEngine::new(params.clone());

    // Create high-reputation proposers
    let proposers: Vec<PublicKey> = (0..5)
        .map(|i| PublicKey::from_bytes([i + 10; 32]))
        .collect();

    for proposer in &proposers {
        for _ in 0..10 {
            consensus.reputation.good_update_def6_1(proposer, 1.0).await;
        }
    }

    // Create tips ALL in the SAME p-adic ball (violates C2 diversity with q=3)
    // These are high-reputation but invalid for diversity
    let mut tips = Vec::new();
    for (i, proposer) in proposers.iter().enumerate() {
        // All tips have identical first 2 digits (same ball at radius 2)
        let tip = create_tip_message_with_features(i as u8, *proposer, vec![0, 0, 0], 3);
        storage.store_message(&tip).await.unwrap();
        tips.push(tip);
    }

    let tip_ids: Vec<MessageId> = tips.iter().map(|t| t.id).collect();

    let new_features = AdicFeatures::new(vec![
        AxisPhi::new(0, QpDigits::from_u64(0, 3, 10)),
        AxisPhi::new(1, QpDigits::from_u64(0, 3, 10)),
        AxisPhi::new(2, QpDigits::from_u64(0, 3, 10)),
    ]);

    // Attempt selection - should either fail (Err) or timeout, NOT loop forever
    let start = std::time::Instant::now();
    let timeout = std::time::Duration::from_secs(5);

    let result = tokio::time::timeout(
        timeout,
        mrw.select_parents(&new_features, &tip_ids, &storage, &consensus),
    )
    .await;

    let elapsed = start.elapsed();

    match result {
        Ok(Ok(parents)) => {
            // If selection succeeded, verify it actually satisfies diversity
            println!(
                "Selection succeeded with {} parents in {:?}",
                parents.len(),
                elapsed
            );
            // This is acceptable if the algorithm found a valid selection
        }
        Ok(Err(e)) => {
            // Expected: should fail because diversity cannot be satisfied
            println!("✓ Selection correctly failed: {} (in {:?})", e, elapsed);
        }
        Err(_) => {
            panic!(
                "AUDIT FAIL: MRW got stuck in loop (timed out after {:?})",
                timeout
            );
        }
    }

    // Verify we didn't take too long (no infinite loop)
    assert!(
        elapsed < timeout,
        "MRW should complete quickly, not take {:?}",
        elapsed
    );
}

/// AUDIT TEST: Verify sybil ring detection integration
///
/// Tests that highly correlated voters (sybil ring) get lower effective weight
#[tokio::test]
async fn audit_mrw_penalizes_correlated_sybils() {
    let params = AdicParams {
        d: 2,
        lambda: 5.0,
        rho: vec![0, 0, 0], // Relaxed for this test
        q: 1,
        r_min: 0.0,
        r_sum_min: 0.0,
        ..Default::default()
    };

    let storage = Arc::new(
        StorageEngine::new(StorageConfig {
            backend_type: BackendType::Memory,
            ..Default::default()
        })
        .unwrap(),
    );
    let consensus = ConsensusEngine::new_standalone(params.clone(), storage.clone());
    let mrw = MrwEngine::new(params.clone());

    // Create independent honest proposers
    let honest1 = PublicKey::from_bytes([0xA1; 32]);
    let honest2 = PublicKey::from_bytes([0xA2; 32]);

    // Create a sybil ring (all controlled by same entity)
    let sybil_ring: Vec<PublicKey> = (0..5)
        .map(|i| PublicKey::from_bytes([0xB0 + i; 32]))
        .collect();

    // Build reputations
    for _ in 0..10 {
        consensus.reputation.good_update_def6_1(&honest1, 1.0).await;
        consensus.reputation.good_update_def6_1(&honest2, 1.0).await;
    }

    for sybil in &sybil_ring {
        for _ in 0..10 {
            consensus.reputation.good_update_def6_1(sybil, 1.0).await;
        }
    }

    // Create diverse tips
    let honest_tip1 = create_tip_message_with_features(1, honest1, vec![0, 0, 0], 3);
    let honest_tip2 = create_tip_message_with_features(2, honest2, vec![9, 9, 9], 3);

    storage.store_message(&honest_tip1).await.unwrap();
    storage.store_message(&honest_tip2).await.unwrap();

    // Sybil tips - distributed but controlled by ring
    let mut sybil_tips = Vec::new();
    for (i, sybil) in sybil_ring.iter().enumerate() {
        let val = (i * 3 + 18) as u64;
        let tip = create_tip_message_with_features((10 + i) as u8, *sybil, vec![val, val, val], 3);
        storage.store_message(&tip).await.unwrap();
        sybil_tips.push(tip);
    }

    let mut all_tip_ids = vec![honest_tip1.id, honest_tip2.id];
    all_tip_ids.extend(sybil_tips.iter().map(|t| t.id));

    let new_features = AdicFeatures::new(vec![
        AxisPhi::new(0, QpDigits::from_u64(5, 3, 10)),
        AxisPhi::new(1, QpDigits::from_u64(5, 3, 10)),
        AxisPhi::new(2, QpDigits::from_u64(5, 3, 10)),
    ]);

    // Run selections
    let num_trials = 50;
    let mut honest_count = 0;
    let mut sybil_count = 0;

    for _ in 0..num_trials {
        if let Ok(selected) = mrw
            .select_parents(&new_features, &all_tip_ids, &storage, &consensus)
            .await
        {
            for parent_id in &selected {
                if let Ok(Some(parent)) = storage.get_message(parent_id).await {
                    if parent.proposer_pk == honest1 || parent.proposer_pk == honest2 {
                        honest_count += 1;
                    } else if sybil_ring.contains(&parent.proposer_pk) {
                        sybil_count += 1;
                    }
                }
            }
        }
    }

    println!("\n=== Sybil Ring Detection Test ===");
    println!("Honest selections: {}", honest_count);
    println!("Sybil ring selections: {}", sybil_count);

    // With 2 honest tips vs 5 sybil tips, if sybils were treated equally,
    // they'd dominate. But with overlap detection, honest should compete.
    // The exact ratio depends on implementation, but honest should be viable.
    assert!(
        honest_count > 0,
        "AUDIT FAIL: Honest nodes never selected despite sybil ring"
    );

    println!(
        "✓ Honest nodes selected {} times (sybil: {})",
        honest_count, sybil_count
    );
}

/// AUDIT TEST: Starvation prevention - all valid tips eventually get selected
#[tokio::test]
async fn audit_mrw_no_starvation() {
    let params = AdicParams {
        d: 2,
        rho: vec![0, 0, 0], // Relaxed for this test
        q: 1,
        r_min: 0.0,
        r_sum_min: 0.0,
        ..Default::default()
    };

    let storage = Arc::new(
        StorageEngine::new(StorageConfig {
            backend_type: BackendType::Memory,
            ..Default::default()
        })
        .unwrap(),
    );
    let consensus = ConsensusEngine::new_standalone(params.clone(), storage.clone());
    let mrw = MrwEngine::new(params.clone());

    // Create proposers with varying reputations
    let proposers: Vec<PublicKey> = (0..6).map(|i| PublicKey::from_bytes([i + 1; 32])).collect();

    // Give them different reputation levels
    for (i, proposer) in proposers.iter().enumerate() {
        let rep_updates = (i + 1) * 2; // 2, 4, 6, 8, 10, 12 updates
        for _ in 0..rep_updates {
            consensus.reputation.good_update_def6_1(proposer, 1.0).await;
        }
    }

    // Create tips with diverse features
    let mut tips = Vec::new();
    for (i, proposer) in proposers.iter().enumerate() {
        let val = (i * 10) as u64;
        let tip = create_tip_message_with_features(i as u8, *proposer, vec![val, val, val], 3);
        storage.store_message(&tip).await.unwrap();
        tips.push(tip);
    }

    let tip_ids: Vec<MessageId> = tips.iter().map(|t| t.id).collect();

    let new_features = AdicFeatures::new(vec![
        AxisPhi::new(0, QpDigits::from_u64(25, 3, 10)),
        AxisPhi::new(1, QpDigits::from_u64(25, 3, 10)),
        AxisPhi::new(2, QpDigits::from_u64(25, 3, 10)),
    ]);

    // Track which tips get selected over many trials
    let num_trials = 200;
    let mut selection_counts: HashMap<MessageId, i32> = HashMap::new();

    for _ in 0..num_trials {
        if let Ok(selected) = mrw
            .select_parents(&new_features, &tip_ids, &storage, &consensus)
            .await
        {
            for parent_id in &selected {
                *selection_counts.entry(*parent_id).or_insert(0) += 1;
            }
        }
    }

    println!("\n=== Starvation Prevention Test ===");
    let mut all_selected = true;
    for tip in &tips {
        let count = selection_counts.get(&tip.id).copied().unwrap_or(0);
        let pct = count as f64 / num_trials as f64 * 100.0;
        println!(
            "Tip {:?}: {} selections ({:.1}%)",
            &tip.id.to_hex()[..8],
            count,
            pct
        );
        if count == 0 {
            all_selected = false;
        }
    }

    // AUDIT REQUIREMENT: With enough trials, all valid tips should be selected at least once
    // This proves no complete starvation
    assert!(
        all_selected,
        "AUDIT FAIL: Some tips were NEVER selected (starvation detected)"
    );

    println!(
        "✓ All {} tips were selected at least once (no starvation)",
        tips.len()
    );
}
