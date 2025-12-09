//! Security attack scenario tests for crypto module
//! Tests resistance against various cryptographic attacks

use adic_crypto::{StandardSigner, UltrametricValidator};
use adic_types::{AdicFeatures, AdicParams, AxisPhi, QpDigits};

#[test]
fn test_signature_forgery_resistance() {
    // Test resistance to signature forgery
    let signer = StandardSigner::new();
    let message = b"Authorize payment of $10000";

    // Create legitimate signature
    let signature = signer.sign(message);
    assert!(signer.verify(message, &signature).is_ok());

    // Attempt to forge signature for different message
    let forged_message = b"Authorize payment of $99999";
    assert!(
        signer.verify(forged_message, &signature).is_err(),
        "Forged message accepted with wrong signature"
    );

    // Attempt to modify signature
    let mut tampered_sig = signature.clone();
    if !tampered_sig.is_empty() {
        tampered_sig[0] ^= 0x01;
    }
    assert!(
        signer.verify(message, &tampered_sig).is_err(),
        "Tampered signature accepted"
    );

    // Test with truncated signature
    let truncated_sig = &signature[..signature.len() / 2];
    assert!(
        signer.verify(message, truncated_sig).is_err(),
        "Truncated signature accepted"
    );
}

#[test]
fn test_threshold_key_security() {
    // Test threshold key generation with proper BLS threshold crypto
    use adic_crypto::bls::{dst, generate_threshold_keys, BLSThresholdSigner, ThresholdConfig};

    // Create 3-of-4 threshold BLS scheme
    let config = ThresholdConfig::new(4, 3).unwrap();
    let (pk_set, shares) = generate_threshold_keys(4, 3).unwrap();

    let signer = BLSThresholdSigner::new(config);
    let message = b"Test message for threshold signature";

    // Generate signature shares from 3 participants
    let sig_shares: Vec<_> = shares
        .iter()
        .enumerate()
        .take(3)
        .map(|(i, share)| {
            signer
                .sign_share(share, i, message, dst::POUW_RECEIPT)
                .unwrap()
        })
        .collect();

    // Aggregate to threshold signature
    let threshold_sig = signer.aggregate_shares(&pk_set, &sig_shares).unwrap();

    // Verify the threshold signature
    let is_valid = signer
        .verify(&pk_set, message, dst::POUW_RECEIPT, &threshold_sig)
        .unwrap();
    assert!(is_valid, "BLS threshold signature should verify");

    // Test that 2 shares are insufficient
    assert!(
        signer.aggregate_shares(&pk_set, &sig_shares[..2]).is_err(),
        "Should fail with insufficient shares"
    );
}

#[test]
fn test_c1_c2_constraint_manipulation() {
    // Test that C1/C2 constraints can't be bypassed
    let params = AdicParams {
        p: 3,
        d: 3,
        rho: vec![2, 2, 1],
        q: 3,
        ..Default::default()
    };

    let validator = UltrametricValidator::new(params);

    // Create parent features that DON'T satisfy C2 (all same ball)
    let non_diverse_parents = vec![
        vec![
            QpDigits::from_u64(0, 3, 5),
            QpDigits::from_u64(0, 3, 5),
            QpDigits::from_u64(0, 3, 5),
        ],
        vec![
            QpDigits::from_u64(0, 3, 5),
            QpDigits::from_u64(0, 3, 5),
            QpDigits::from_u64(0, 3, 5),
        ],
        vec![
            QpDigits::from_u64(0, 3, 5),
            QpDigits::from_u64(0, 3, 5),
            QpDigits::from_u64(0, 3, 5),
        ],
    ];

    // C2 should fail - all parents in same ball
    let (c2_passed, _counts) = validator.verify_c2_diversity(&non_diverse_parents).unwrap();
    assert!(
        !c2_passed,
        "C2 should fail when all parents are in the same ball"
    );

    // Create diverse parents that DO satisfy C2
    let diverse_parents = vec![
        vec![
            QpDigits::from_u64(0, 3, 5),
            QpDigits::from_u64(0, 3, 5),
            QpDigits::from_u64(0, 3, 5),
        ],
        vec![
            QpDigits::from_u64(9, 3, 5),
            QpDigits::from_u64(3, 3, 5),
            QpDigits::from_u64(1, 3, 5),
        ],
        vec![
            QpDigits::from_u64(3, 3, 5),
            QpDigits::from_u64(9, 3, 5),
            QpDigits::from_u64(2, 3, 5),
        ],
        vec![
            QpDigits::from_u64(1, 3, 5),
            QpDigits::from_u64(1, 3, 5),
            QpDigits::from_u64(3, 3, 5),
        ],
    ];

    // C2 should pass with diverse parents
    let (c2_passed, counts) = validator.verify_c2_diversity(&diverse_parents).unwrap();
    assert!(
        c2_passed,
        "C2 should pass with diverse parents, got counts: {:?}",
        counts
    );
}

#[test]
fn test_ball_membership_verification() {
    // Test that ball ID computation is deterministic and correct
    let params = AdicParams {
        p: 3,
        d: 3,
        rho: vec![2, 2, 1],
        q: 3,
        ..Default::default()
    };

    let validator = UltrametricValidator::new(params);
    let features = AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(42, 3, 5))]);

    // Ball ID should be deterministic
    let ball_id1 = validator.compute_ball_id(&features, adic_types::AxisId(0), 2);
    let ball_id2 = validator.compute_ball_id(&features, adic_types::AxisId(0), 2);
    assert_eq!(ball_id1, ball_id2, "Ball ID should be deterministic");

    // Different features should have different ball IDs (usually)
    let other_features = AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(100, 3, 5))]);
    let other_ball_id = validator.compute_ball_id(&other_features, adic_types::AxisId(0), 2);
    assert_ne!(
        ball_id1, other_ball_id,
        "Different features should have different ball IDs"
    );
}

#[test]
fn test_security_score_computation() {
    // Test that security score computation is consistent
    use adic_types::{AdicMessage, AdicMeta, MessageId, PublicKey};
    use chrono::Utc;

    let params = AdicParams {
        p: 3,
        d: 3,
        rho: vec![2, 2, 1],
        q: 3,
        ..Default::default()
    };

    let validator = UltrametricValidator::new(params.clone());

    let features = AdicFeatures::new(vec![
        AxisPhi::new(0, QpDigits::from_u64(10, 3, 5)),
        AxisPhi::new(1, QpDigits::from_u64(20, 3, 5)),
        AxisPhi::new(2, QpDigits::from_u64(30, 3, 5)),
    ]);

    let message = AdicMessage::new(
        vec![
            MessageId::new(b"p1"),
            MessageId::new(b"p2"),
            MessageId::new(b"p3"),
        ],
        features,
        AdicMeta::new(Utc::now()),
        PublicKey::from_bytes([0; 32]),
        vec![],
    );

    let parent_features = vec![
        vec![
            QpDigits::from_u64(19, 3, 5),
            QpDigits::from_u64(29, 3, 5),
            QpDigits::from_u64(33, 3, 5),
        ],
        vec![
            QpDigits::from_u64(11, 3, 5),
            QpDigits::from_u64(21, 3, 5),
            QpDigits::from_u64(31, 3, 5),
        ],
    ];

    let score = validator.compute_security_score(&message, &parent_features);
    assert!(score > 0.0, "Security score should be positive");
    assert!(
        score <= params.d as f64,
        "Security score should be bounded by d"
    );

    // Score should be deterministic
    let score2 = validator.compute_security_score(&message, &parent_features);
    assert_eq!(score, score2, "Security score should be deterministic");
}
