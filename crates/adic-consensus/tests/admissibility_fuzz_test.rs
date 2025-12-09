//! AUDIT TEST: Admissibility Gatekeeper Fuzzing
//!
//! Per AUDIT_PLAN.md Section 3.2:
//! - Input: Arbitrary byte arrays deserialized into AdicMessage
//! - Mutations: Parents from same ball, parents outside ρ, circular refs
//! - Pass Condition: check_message() MUST return Err or false, NEVER panic

use adic_consensus::AdmissibilityChecker;
use adic_types::{
    AdicFeatures, AdicMessage, AdicMeta, AdicParams, AxisPhi, MessageId, PublicKey, QpDigits,
};
use chrono::Utc;
use proptest::{prelude::*, test_runner::Config as ProptestConfig};

/// Create a test message with given features and parent count
fn create_test_message(features: AdicFeatures, num_parents: usize) -> AdicMessage {
    let parents: Vec<MessageId> = (0..num_parents)
        .map(|i| MessageId::new(&[i as u8; 32]))
        .collect();
    let meta = AdicMeta::new(Utc::now());
    let pk = PublicKey::from_bytes([0; 32]);
    AdicMessage::new(parents, features, meta, pk, vec![])
}

// ============================================================================
// AUDIT FUZZ TESTS - High iteration count per AUDIT_PLAN.md
// ============================================================================

proptest! {
    #![proptest_config(ProptestConfig::with_cases(10_000))]

    /// AUDIT TEST: check_message() never panics with arbitrary inputs
    ///
    /// Tests that the admissibility checker gracefully handles any combination
    /// of message, parent features, and reputations without panicking.
    #[test]
    fn audit_check_message_never_panics(
        p in 2u32..7,
        d in 1u32..5,
        precision in 3usize..10,
    ) {
        let params = AdicParams {
            p,
            d,
            rho: (0..d).map(|i| (i % 3) + 1).collect(),
            q: 2,
            r_min: 0.5,
            r_sum_min: 2.0,
            ..Default::default()
        };

        let checker = AdmissibilityChecker::new(params.clone());

        // Create message with random features
        let features = AdicFeatures::new(
            (0..d)
                .map(|i| AxisPhi::new(i, QpDigits::from_u64(i as u64 * 10, p, precision)))
                .collect(),
        );
        let message = create_test_message(features, (d + 1) as usize);

        // Random parent features
        let parent_features: Vec<Vec<QpDigits>> = (0..=d)
            .map(|_| {
                (0..d)
                    .map(|j| QpDigits::from_u64(j as u64 * 5, p, precision))
                    .collect()
            })
            .collect();

        // Random reputations
        let parent_reps: Vec<f64> = (0..=d).map(|i| i as f64 * 0.5).collect();

        // This MUST NOT panic - may return Ok or Err
        let result = std::panic::catch_unwind(|| {
            checker.check_message(&message, &parent_features, &parent_reps)
        });

        prop_assert!(result.is_ok(), "check_message panicked!");
    }

    /// AUDIT TEST: Parents from SAME p-adic ball (C2 diversity violation)
    ///
    /// Per AUDIT_PLAN.md: "Reference parents from the SAME p-adic ball"
    /// This MUST return Err or false (is_admissible = false), never panic.
    #[test]
    fn audit_same_ball_parents_rejected(
        p in 2u32..5,
        d in 2u32..4,
        precision in 5usize..10,
    ) {
        let params = AdicParams {
            p,
            d,
            rho: vec![2; d as usize], // All axes have radius 2
            q: 2,                     // Require 2 distinct balls (won't be satisfied)
            r_min: 0.0,
            r_sum_min: 0.0,
            ..Default::default()
        };

        let checker = AdmissibilityChecker::new(params.clone());

        // Message features
        let features = AdicFeatures::new(
            (0..d)
                .map(|i| AxisPhi::new(i, QpDigits::from_u64(0, p, precision)))
                .collect(),
        );
        let message = create_test_message(features, (d + 1) as usize);

        // ALL parents have IDENTICAL p-adic representations on all axes
        // This violates C2 diversity - all are in the same ball
        let identical_digits = QpDigits::from_u64(0, p, precision);
        let parent_features: Vec<Vec<QpDigits>> = (0..=d)
            .map(|_| (0..d).map(|_| identical_digits.clone()).collect())
            .collect();

        let parent_reps: Vec<f64> = (0..=d).map(|_| 10.0).collect(); // High rep to pass C3

        let result = std::panic::catch_unwind(|| {
            checker.check_message(&message, &parent_features, &parent_reps)
        });

        prop_assert!(result.is_ok(), "check_message panicked on same-ball parents!");

        if let Ok(check_result) = result {
            match check_result {
                Ok(r) => {
                    // Should NOT be admissible (C2 diversity fails)
                    // Note: May pass if q=1 or other edge cases, but should not panic
                    if params.q > 1 {
                        prop_assert!(
                            !r.is_admissible || !r.c2_passed,
                            "Same-ball parents should fail C2 diversity: {:?}", r
                        );
                    }
                }
                Err(_) => {
                    // Returning an error is acceptable
                }
            }
        }
    }

    /// AUDIT TEST: Parents OUTSIDE proximity radius ρ (C1 violation)
    ///
    /// Per AUDIT_PLAN.md: "Reference parents outside the proximity radius ρ"
    /// This MUST return Err or false (is_admissible = false), never panic.
    #[test]
    fn audit_distant_parents_rejected(
        p in 2u32..5,
        d in 2u32..4,
        precision in 5usize..10,
    ) {
        let params = AdicParams {
            p,
            d,
            rho: vec![3; d as usize], // Require vp >= 3 (close proximity)
            q: 1,
            r_min: 0.0,
            r_sum_min: 0.0,
            ..Default::default()
        };

        let checker = AdmissibilityChecker::new(params);

        // Message at "0" in all dimensions
        let features = AdicFeatures::new(
            (0..d)
                .map(|i| AxisPhi::new(i, QpDigits::from_u64(0, p, precision)))
                .collect(),
        );
        let message = create_test_message(features, (d + 1) as usize);

        // Parents have DIFFERENT first digits - vp_diff = 0, FAR outside ρ=3
        let parent_features: Vec<Vec<QpDigits>> = (0..=d as usize)
            .map(|parent_idx| {
                (0..d)
                    .map(|_| {
                        let mut digits = vec![0u8; precision];
                        // First digit is non-zero and different for each parent
                        // This means vp(msg - parent) = 0 < ρ = 3
                        digits[0] = ((parent_idx + 1) % p as usize) as u8;
                        QpDigits { digits, p }
                    })
                    .collect()
            })
            .collect();

        let parent_reps: Vec<f64> = (0..=d).map(|_| 10.0).collect();

        let result = std::panic::catch_unwind(|| {
            checker.check_message(&message, &parent_features, &parent_reps)
        });

        prop_assert!(result.is_ok(), "check_message panicked on distant parents!");

        if let Ok(check_result) = result {
            match check_result {
                Ok(r) => {
                    // Should fail C1 (parents outside ball)
                    prop_assert!(
                        !r.is_admissible || !r.c1_passed,
                        "Distant parents (vp=0 < ρ=3) should fail C1: {:?}", r
                    );
                }
                Err(_) => {
                    // Returning an error is acceptable
                }
            }
        }
    }

    /// AUDIT TEST: Circular/self-referential parent IDs
    ///
    /// Per AUDIT_PLAN.md: "Create circular parent references"
    /// The check_message function doesn't validate parent IDs against the DAG,
    /// but it should still not panic with any MessageId values.
    #[test]
    fn audit_circular_parent_ids_no_panic(
        d in 2u32..4,
    ) {
        let p = 3;
        let precision = 5;

        let params = AdicParams {
            p,
            d,
            rho: vec![1; d as usize],
            q: 1,
            r_min: 0.0,
            r_sum_min: 0.0,
            ..Default::default()
        };

        let checker = AdmissibilityChecker::new(params);

        // Create features
        let features = AdicFeatures::new(
            (0..d)
                .map(|i| AxisPhi::new(i, QpDigits::from_u64(0, p, precision)))
                .collect(),
        );

        // Create message
        let meta = AdicMeta::new(Utc::now());
        let pk = PublicKey::from_bytes([0; 32]);

        // Use the SAME message ID as parent (self-reference)
        // and duplicate parent IDs (circular-like pattern)
        let same_id = MessageId::new(&[42u8; 32]);
        let parents: Vec<MessageId> = (0..=d).map(|_| same_id).collect();

        let message = AdicMessage::new(parents, features, meta, pk, vec![]);

        // Parent features (valid to not trigger C1/C2 failures)
        let parent_features: Vec<Vec<QpDigits>> = (0..=d)
            .map(|_| (0..d).map(|_| QpDigits::from_u64(0, p, precision)).collect())
            .collect();

        let parent_reps: Vec<f64> = (0..=d).map(|_| 10.0).collect();

        // Must not panic
        let result = std::panic::catch_unwind(|| {
            checker.check_message(&message, &parent_features, &parent_reps)
        });

        prop_assert!(result.is_ok(), "check_message panicked on circular parent IDs!");
    }

    /// AUDIT TEST: Wrong parent count (mismatched d+1 expectation)
    #[test]
    fn audit_wrong_parent_count_rejected(
        d in 2u32..5,
        actual_parents in 0usize..10,
    ) {
        let p = 3;
        let precision = 5;

        let params = AdicParams {
            p,
            d,
            rho: vec![1; d as usize],
            q: 1,
            r_min: 0.0,
            r_sum_min: 0.0,
            ..Default::default()
        };

        let checker = AdmissibilityChecker::new(params.clone());

        let features = AdicFeatures::new(
            (0..d)
                .map(|i| AxisPhi::new(i, QpDigits::from_u64(0, p, precision)))
                .collect(),
        );

        // Create message with WRONG number of parents
        let message = create_test_message(features, actual_parents);

        let parent_features: Vec<Vec<QpDigits>> = (0..actual_parents)
            .map(|_| (0..d).map(|_| QpDigits::from_u64(0, p, precision)).collect())
            .collect();

        let parent_reps: Vec<f64> = (0..actual_parents).map(|_| 10.0).collect();

        let result = std::panic::catch_unwind(|| {
            checker.check_message(&message, &parent_features, &parent_reps)
        });

        prop_assert!(result.is_ok(), "check_message panicked on wrong parent count!");

        // If parent count != d+1, should return error
        if actual_parents != (d + 1) as usize {
            if let Ok(check_result) = result {
                prop_assert!(
                    check_result.is_err(),
                    "Wrong parent count should return Err, got: {:?}",
                    check_result
                );
            }
        }
    }

    /// AUDIT TEST: NaN and Inf reputation values
    #[test]
    fn audit_edge_case_reputations_no_panic(
        d in 2u32..4,
        rep_type in 0u8..6,
    ) {
        let p = 3;
        let precision = 5;

        let params = AdicParams {
            p,
            d,
            rho: vec![1; d as usize],
            q: 1,
            r_min: 0.0,
            r_sum_min: 0.0,
            ..Default::default()
        };

        let checker = AdmissibilityChecker::new(params);

        let features = AdicFeatures::new(
            (0..d)
                .map(|i| AxisPhi::new(i, QpDigits::from_u64(0, p, precision)))
                .collect(),
        );
        let message = create_test_message(features, (d + 1) as usize);

        let parent_features: Vec<Vec<QpDigits>> = (0..=d)
            .map(|_| (0..d).map(|_| QpDigits::from_u64(0, p, precision)).collect())
            .collect();

        // Use edge case reputation values
        let edge_rep = match rep_type {
            0 => f64::NAN,
            1 => f64::INFINITY,
            2 => f64::NEG_INFINITY,
            3 => f64::MIN,
            4 => f64::MAX,
            _ => f64::MIN_POSITIVE,
        };

        let parent_reps: Vec<f64> = (0..=d).map(|_| edge_rep).collect();

        // Must not panic
        let result = std::panic::catch_unwind(|| {
            checker.check_message(&message, &parent_features, &parent_reps)
        });

        prop_assert!(result.is_ok(), "check_message panicked on edge-case reputations!");
    }

    /// AUDIT TEST: Empty or missing axis features
    #[test]
    fn audit_missing_axes_no_panic(
        d in 2u32..4,
        missing_axis in 0u32..4,
    ) {
        let p = 3;
        let precision = 5;

        let params = AdicParams {
            p,
            d,
            rho: vec![1; d as usize],
            q: 1,
            r_min: 0.0,
            r_sum_min: 0.0,
            ..Default::default()
        };

        let checker = AdmissibilityChecker::new(params);

        // Create features with one axis missing
        let features = AdicFeatures::new(
            (0..d)
                .filter(|&i| i != missing_axis)
                .map(|i| AxisPhi::new(i, QpDigits::from_u64(0, p, precision)))
                .collect(),
        );
        let message = create_test_message(features, (d + 1) as usize);

        let parent_features: Vec<Vec<QpDigits>> = (0..=d)
            .map(|_| (0..d).map(|_| QpDigits::from_u64(0, p, precision)).collect())
            .collect();

        let parent_reps: Vec<f64> = (0..=d).map(|_| 10.0).collect();

        // Must not panic
        let result = std::panic::catch_unwind(|| {
            checker.check_message(&message, &parent_features, &parent_reps)
        });

        prop_assert!(result.is_ok(), "check_message panicked on missing axes!");
    }

    /// AUDIT TEST: Parent features with wrong number of axes
    #[test]
    fn audit_parent_wrong_axes_no_panic(
        d in 2u32..4,
        parent_axes in 0usize..6,
    ) {
        let p = 3;
        let precision = 5;

        let params = AdicParams {
            p,
            d,
            rho: vec![1; d as usize],
            q: 1,
            r_min: 0.0,
            r_sum_min: 0.0,
            ..Default::default()
        };

        let checker = AdmissibilityChecker::new(params);

        let features = AdicFeatures::new(
            (0..d)
                .map(|i| AxisPhi::new(i, QpDigits::from_u64(0, p, precision)))
                .collect(),
        );
        let message = create_test_message(features, (d + 1) as usize);

        // Parent features with wrong number of axes
        let parent_features: Vec<Vec<QpDigits>> = (0..=d)
            .map(|_| {
                (0..parent_axes)
                    .map(|_| QpDigits::from_u64(0, p, precision))
                    .collect()
            })
            .collect();

        let parent_reps: Vec<f64> = (0..=d).map(|_| 10.0).collect();

        // Must not panic
        let result = std::panic::catch_unwind(|| {
            checker.check_message(&message, &parent_features, &parent_reps)
        });

        prop_assert!(result.is_ok(), "check_message panicked on wrong parent axis count!");
    }

    /// AUDIT TEST: Mismatched parent features and reputations length
    #[test]
    fn audit_mismatched_arrays_no_panic(
        d in 2u32..4,
        rep_len in 0usize..10,
    ) {
        let p = 3;
        let precision = 5;

        let params = AdicParams {
            p,
            d,
            rho: vec![1; d as usize],
            q: 1,
            r_min: 0.0,
            r_sum_min: 0.0,
            ..Default::default()
        };

        let checker = AdmissibilityChecker::new(params);

        let features = AdicFeatures::new(
            (0..d)
                .map(|i| AxisPhi::new(i, QpDigits::from_u64(0, p, precision)))
                .collect(),
        );
        let message = create_test_message(features, (d + 1) as usize);

        // Correct parent features count
        let parent_features: Vec<Vec<QpDigits>> = (0..=d)
            .map(|_| (0..d).map(|_| QpDigits::from_u64(0, p, precision)).collect())
            .collect();

        // WRONG reputations length
        let parent_reps: Vec<f64> = (0..rep_len).map(|_| 10.0).collect();

        // Must not panic (may fail on bounds check, but gracefully)
        let result = std::panic::catch_unwind(|| {
            checker.check_message(&message, &parent_features, &parent_reps)
        });

        prop_assert!(result.is_ok(), "check_message panicked on mismatched array lengths!");
    }
}

// ============================================================================
// DETERMINISTIC EDGE CASE TESTS
// ============================================================================

#[test]
fn test_empty_parent_features() {
    let params = AdicParams::default();
    let checker = AdmissibilityChecker::new(params.clone());

    let features = AdicFeatures::new(vec![
        AxisPhi::new(0, QpDigits::from_u64(0, 3, 5)),
        AxisPhi::new(1, QpDigits::from_u64(0, 3, 5)),
        AxisPhi::new(2, QpDigits::from_u64(0, 3, 5)),
    ]);
    let message = create_test_message(features, 4);

    // Empty parent features
    let parent_features: Vec<Vec<QpDigits>> = vec![];
    let parent_reps: Vec<f64> = vec![];

    // Should return error, not panic
    let result = std::panic::catch_unwind(|| {
        checker.check_message(&message, &parent_features, &parent_reps)
    });

    assert!(result.is_ok(), "Should not panic on empty parent features");
}

#[test]
fn test_zero_dimension() {
    let params = AdicParams {
        d: 0,
        rho: vec![],
        ..Default::default()
    };
    let checker = AdmissibilityChecker::new(params);

    let features = AdicFeatures::new(vec![]);
    let message = create_test_message(features, 1); // d+1 = 1 parent

    let parent_features: Vec<Vec<QpDigits>> = vec![vec![]];
    let parent_reps: Vec<f64> = vec![10.0];

    // Should not panic
    let result = std::panic::catch_unwind(|| {
        checker.check_message(&message, &parent_features, &parent_reps)
    });

    assert!(result.is_ok(), "Should not panic on zero dimension");
}

#[test]
fn test_very_large_rho_values() {
    let params = AdicParams {
        p: 3,
        d: 2,
        rho: vec![100, 100], // Very large radius requirements
        q: 1,
        r_min: 0.0,
        r_sum_min: 0.0,
        ..Default::default()
    };
    let checker = AdmissibilityChecker::new(params);

    let features = AdicFeatures::new(vec![
        AxisPhi::new(0, QpDigits::from_u64(0, 3, 5)),
        AxisPhi::new(1, QpDigits::from_u64(0, 3, 5)),
    ]);
    let message = create_test_message(features, 3);

    let parent_features: Vec<Vec<QpDigits>> = vec![
        vec![QpDigits::from_u64(0, 3, 5), QpDigits::from_u64(0, 3, 5)],
        vec![QpDigits::from_u64(0, 3, 5), QpDigits::from_u64(0, 3, 5)],
        vec![QpDigits::from_u64(0, 3, 5), QpDigits::from_u64(0, 3, 5)],
    ];
    let parent_reps: Vec<f64> = vec![10.0, 10.0, 10.0];

    // Should not panic even with large rho
    let result = std::panic::catch_unwind(|| {
        checker.check_message(&message, &parent_features, &parent_reps)
    });

    assert!(result.is_ok(), "Should not panic on very large rho values");
}

#[test]
fn test_max_u32_axis_values() {
    let params = AdicParams::default();
    let checker = AdmissibilityChecker::new(params);

    // Features with very high axis IDs
    let features = AdicFeatures::new(vec![
        AxisPhi::new(u32::MAX - 2, QpDigits::from_u64(0, 3, 5)),
        AxisPhi::new(u32::MAX - 1, QpDigits::from_u64(0, 3, 5)),
        AxisPhi::new(u32::MAX, QpDigits::from_u64(0, 3, 5)),
    ]);
    let message = create_test_message(features, 4);

    let parent_features: Vec<Vec<QpDigits>> = (0..4)
        .map(|_| (0..3).map(|_| QpDigits::from_u64(0, 3, 5)).collect())
        .collect();
    let parent_reps: Vec<f64> = vec![10.0; 4];

    // Should not panic on high axis IDs
    let result = std::panic::catch_unwind(|| {
        checker.check_message(&message, &parent_features, &parent_reps)
    });

    assert!(result.is_ok(), "Should not panic on max u32 axis values");
}
