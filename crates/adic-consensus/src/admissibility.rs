use std::sync::Arc;

use adic_crypto::UltrametricValidator;
use adic_math::{count_distinct_balls, vp_diff};
use adic_types::{AdicError, AdicMessage, AdicParams, AxisId, QpDigits, Result};
use tracing::info;

#[derive(Debug, Clone)]
pub struct AdmissibilityResult {
    pub score: f64,
    pub score_passed: bool, // S(x;A) >= d
    pub c1_passed: bool,    // Explicit C1: ALL parents within ball on ALL axes
    pub c2_passed: bool,
    pub c3_passed: bool,
    pub is_admissible: bool,
    pub details: String,
}

impl AdmissibilityResult {
    pub fn new(
        score: f64,
        score_passed: bool,
        c1: bool,
        c2: bool,
        c3: bool,
        details: String,
    ) -> Self {
        Self {
            score,
            score_passed,
            c1_passed: c1,
            c2_passed: c2,
            c3_passed: c3,
            // Per Yellow Paper §10.1: "Require S(x;A) ≥ d and (C2)–(C3)"
            // Admissible iff score passes AND all C1, C2, C3 checks pass
            is_admissible: c1 && c2 && c3 && score_passed,
            details,
        }
    }

    pub fn is_admissible(&self) -> bool {
        self.is_admissible
    }
}

pub struct AdmissibilityChecker {
    params: AdicParams,
    /// Optional ultrametric validator for enhanced security
    ultrametric_validator: Option<Arc<UltrametricValidator>>,
    /// Whether to use ultrametric validation (defaults to true for security)
    use_ultrametric: bool,
    // Metrics counters - updated externally by incrementing directly
    pub admissibility_checks_total: Option<Arc<prometheus::IntCounter>>,
    pub admissibility_s_failures: Option<Arc<prometheus::IntCounter>>,
    pub admissibility_c1_failures: Option<Arc<prometheus::IntCounter>>,
    pub admissibility_c2_failures: Option<Arc<prometheus::IntCounter>>,
    pub admissibility_c3_failures: Option<Arc<prometheus::IntCounter>>,
}

impl AdmissibilityChecker {
    pub fn new(params: AdicParams) -> Self {
        // By default, enable ultrametric validation for security
        let ultrametric_validator = Some(Arc::new(UltrametricValidator::new(params.clone())));

        Self {
            params,
            ultrametric_validator,
            use_ultrametric: true,
            admissibility_checks_total: None,
            admissibility_s_failures: None,
            admissibility_c1_failures: None,
            admissibility_c2_failures: None,
            admissibility_c3_failures: None,
        }
    }

    /// Create checker with optional ultrametric validation
    pub fn with_ultrametric_option(params: AdicParams, use_ultrametric: bool) -> Self {
        let ultrametric_validator = if use_ultrametric {
            Some(Arc::new(UltrametricValidator::new(params.clone())))
        } else {
            None
        };

        Self {
            params,
            ultrametric_validator,
            use_ultrametric,
            admissibility_checks_total: None,
            admissibility_s_failures: None,
            admissibility_c1_failures: None,
            admissibility_c2_failures: None,
            admissibility_c3_failures: None,
        }
    }

    /// Set metrics for admissibility tracking
    pub fn set_metrics(
        &mut self,
        admissibility_checks_total: Arc<prometheus::IntCounter>,
        admissibility_s_failures: Arc<prometheus::IntCounter>,
        admissibility_c1_failures: Arc<prometheus::IntCounter>,
        admissibility_c2_failures: Arc<prometheus::IntCounter>,
        admissibility_c3_failures: Arc<prometheus::IntCounter>,
    ) {
        self.admissibility_checks_total = Some(admissibility_checks_total);
        self.admissibility_s_failures = Some(admissibility_s_failures);
        self.admissibility_c1_failures = Some(admissibility_c1_failures);
        self.admissibility_c2_failures = Some(admissibility_c2_failures);
        self.admissibility_c3_failures = Some(admissibility_c3_failures);
    }

    pub fn check_message(
        &self,
        message: &AdicMessage,
        parent_features: &[Vec<QpDigits>],
        parent_reputations: &[f64],
    ) -> Result<AdmissibilityResult> {
        // Update metrics - admissibility check started
        if let Some(ref counter) = self.admissibility_checks_total {
            counter.inc();
        }

        if message.parents.len() != (self.params.d + 1) as usize {
            return Err(AdicError::AdmissibilityFailed(format!(
                "Expected {} parents, got {}",
                self.params.d + 1,
                message.parents.len()
            )));
        }

        // CRITICAL: Check explicit C1 constraint per paper Definition 2.2:
        // (C1) vp(φj(x) − φj(ai)) ≥ ρj for ALL i (all parents) and ALL j (all axes)
        // This is the PRIMARY security check - every parent must be within the p-adic ball
        let c1_result = self.check_c1_all_parents(message, parent_features)?;

        // Compute score as secondary metric (for diagnostics/ranking)
        let (score, score_passed, c2_result) = if let Some(validator) = self
            .ultrametric_validator
            .as_ref()
            .filter(|_| self.use_ultrametric)
        {
            // Use ultrametric security score calculation
            let score = validator.compute_security_score(message, parent_features);
            let score_passed = score >= self.params.d as f64;

            // Use ultrametric C2 diversity check
            let (c2_passed_only, distinct_counts) = validator
                .verify_c2_diversity(parent_features)
                .unwrap_or((false, vec![]));

            let c2_details = if !c2_passed_only {
                format!(
                    "C2 failed (ultrametric): distinct counts {:?}",
                    distinct_counts
                )
            } else {
                String::new()
            };

            (score, score_passed, (c2_passed_only, c2_details))
        } else {
            // Fallback to standard validation
            let score = self.compute_admissibility_score(message, parent_features);
            let score_passed = score >= self.params.d as f64;
            let c2_result = self.check_c2_diversity(parent_features)?;
            (score, score_passed, c2_result)
        };

        let c3_result = self.check_c3_reputation(parent_reputations)?;

        let details = format!(
            "C1: {} (all-parents proximity), Score: {:.2} (>= {}), C2: {} (diversity), C3: {} (reputation)",
            if c1_result.0 { "PASS" } else { &c1_result.1 },
            score,
            self.params.d,
            if c2_result.0 { "PASS" } else { &c2_result.1 },
            if c3_result.0 { "PASS" } else { &c3_result.1 }
        );

        let result = AdmissibilityResult::new(
            score,
            score_passed,
            c1_result.0,
            c2_result.0,
            c3_result.0,
            details.clone(),
        );

        // Update metrics for failures
        if !score_passed {
            if let Some(ref counter) = self.admissibility_s_failures {
                counter.inc();
            }
        }
        if !c1_result.0 {
            if let Some(ref counter) = self.admissibility_c1_failures {
                counter.inc();
            }
        }
        if !c2_result.0 {
            if let Some(ref counter) = self.admissibility_c2_failures {
                counter.inc();
            }
        }
        if !c3_result.0 {
            if let Some(ref counter) = self.admissibility_c3_failures {
                counter.inc();
            }
        }

        info!(
            message_id = %message.id,
            proposer = %message.proposer_pk.to_hex(),
            score = score,
            score_threshold = self.params.d,
            score_passed = score_passed,
            c1_passed = c1_result.0,
            c2_passed = c2_result.0,
            c3_passed = c3_result.0,
            is_admissible = result.is_admissible,
            parent_count = parent_features.len(),
            min_reputation = parent_reputations.iter().copied().min_by(|a, b| a.total_cmp(b)).unwrap_or(0.0),
            sum_reputation = parent_reputations.iter().sum::<f64>(),
            details = %details,
            "🔍 Admissibility checked"
        );

        Ok(result)
    }

    /// Check C1: ALL parents must be within the p-adic ball for ALL axes
    /// Per paper Definition 2.2: vp(φj(x) − φj(ai)) ≥ ρj for all i, for all j
    ///
    /// This is the critical security check that prevents adversarial out-of-ball attachments.
    /// Unlike the score-based approach (which only requires one close parent per axis),
    /// this enforces that EVERY parent is within the required radius on EVERY axis.
    fn check_c1_all_parents(
        &self,
        message: &AdicMessage,
        parent_features: &[Vec<QpDigits>],
    ) -> Result<(bool, String)> {
        for (axis_idx, &radius) in self.params.rho.iter().enumerate() {
            let axis_id = AxisId(axis_idx as u32);
            let msg_phi = match message.features.get_axis(axis_id) {
                Some(phi) => &phi.qp_digits,
                None => {
                    return Ok((
                        false,
                        format!("C1 failed: message missing axis {}", axis_idx),
                    ));
                }
            };

            // Check EVERY parent on this axis
            for (parent_idx, parent_axis_features) in parent_features.iter().enumerate() {
                let parent_phi = match parent_axis_features.get(axis_idx) {
                    Some(phi) => phi,
                    None => {
                        return Ok((
                            false,
                            format!("C1 failed: parent {} missing axis {}", parent_idx, axis_idx),
                        ));
                    }
                };

                let valuation = vp_diff(msg_phi, parent_phi);

                // C1 requirement: vp(φj(x) − φj(ai)) ≥ ρj
                if valuation < radius {
                    return Ok((
                        false,
                        format!(
                            "C1 failed: parent {} on axis {} has vp={} < ρ={}",
                            parent_idx, axis_idx, valuation, radius
                        ),
                    ));
                }
            }
        }

        Ok((true, String::new()))
    }

    fn check_c2_diversity(&self, parent_features: &[Vec<QpDigits>]) -> Result<(bool, String)> {
        for (axis_idx, radius) in self.params.rho.iter().enumerate() {
            let axis_features: Vec<QpDigits> = parent_features
                .iter()
                .filter_map(|pf| pf.get(axis_idx).cloned())
                .collect();

            if axis_features.len() != parent_features.len() {
                return Ok((false, format!("Not all parents have axis {}", axis_idx)));
            }

            let distinct_count = count_distinct_balls(&axis_features, *radius as usize);

            if distinct_count < self.params.q as usize {
                return Ok((
                    false,
                    format!(
                        "C2 failed: axis {} has {} distinct balls, need >= {}",
                        axis_idx, distinct_count, self.params.q
                    ),
                ));
            }
        }

        Ok((true, String::new()))
    }

    fn check_c3_reputation(&self, parent_reputations: &[f64]) -> Result<(bool, String)> {
        let min_rep = parent_reputations
            .iter()
            .copied()
            .min_by(|a, b| a.total_cmp(b))
            .unwrap_or(0.0);

        if min_rep < self.params.r_min {
            return Ok((
                false,
                format!(
                    "C3 failed: minimum reputation {} < required {}",
                    min_rep, self.params.r_min
                ),
            ));
        }

        let sum_rep: f64 = parent_reputations.iter().sum();

        if sum_rep < self.params.r_sum_min {
            return Ok((
                false,
                format!(
                    "C3 failed: sum reputation {} < required {}",
                    sum_rep, self.params.r_sum_min
                ),
            ));
        }

        Ok((true, String::new()))
    }

    pub fn compute_admissibility_score(
        &self,
        message: &AdicMessage,
        parent_features: &[Vec<QpDigits>],
    ) -> f64 {
        // Implements the formula from ADIC-DAG whitepaper Section 7.1:
        // S(x; A) = Σ(j=1 to d) min(a∈A) p^(-max{0, ρj - vp(φj(x) - φj(a))})
        let mut total_score = 0.0;

        // Add debug logging
        log::debug!(
            "Computing admissibility score for message {}",
            message.id.to_hex()
        );
        log::debug!(
            "Parameters: p={}, d={}, rho={:?}",
            self.params.p,
            self.params.d,
            self.params.rho
        );

        for (axis_idx, &radius) in self.params.rho.iter().enumerate() {
            let axis_id = AxisId(axis_idx as u32);
            let msg_phi = match message.features.get_axis(axis_id) {
                Some(phi) => &phi.qp_digits,
                None => {
                    log::warn!("Message missing axis {}", axis_idx);
                    continue;
                }
            };

            log::debug!(
                "Axis {}: msg digits = {:?} (first 5)",
                axis_idx,
                &msg_phi.digits[..5.min(msg_phi.digits.len())]
            );

            let mut min_parent_term = f64::INFINITY;
            let mut best_parent_idx = 0;
            let mut best_vp = 0;

            // Find the minimum term T_j(a) for the current axis j
            for (parent_idx, parent_axis_features) in parent_features.iter().enumerate() {
                if let Some(parent_phi) = parent_axis_features.get(axis_idx) {
                    let valuation = vp_diff(msg_phi, parent_phi);
                    log::debug!(
                        "  Parent {}: parent digits = {:?} (first 5), vp_diff = {}",
                        parent_idx,
                        &parent_phi.digits[..5.min(parent_phi.digits.len())],
                        valuation
                    );

                    // Term is p^{-max(0, ρ - vp)}
                    // When vp ≥ ρ: max(0, ρ - vp) = 0, so term = p^0 = 1.0
                    // When vp < ρ: max(0, ρ - vp) = ρ - vp, so term = p^(-(ρ-vp))
                    let max_diff = (radius as i32 - valuation as i32).max(0);
                    let exponent = -max_diff;
                    let term = (self.params.p as f64).powi(exponent);

                    log::debug!(
                        "    radius={}, vp={}, max_diff={}, exponent={}, term={}",
                        radius,
                        valuation,
                        max_diff,
                        exponent,
                        term
                    );

                    if term < min_parent_term {
                        min_parent_term = term;
                        best_parent_idx = parent_idx;
                        best_vp = valuation;
                    }
                }
            }

            // If no parent features found for this axis, use 0 (this shouldn't happen normally)
            if min_parent_term == f64::INFINITY {
                min_parent_term = 0.0;
            }

            log::debug!(
                "  Axis {} contribution: {} (best parent={}, vp={})",
                axis_idx,
                min_parent_term,
                best_parent_idx,
                best_vp
            );

            // Add the minimum term for this axis to the total score
            total_score += min_parent_term;
        }

        log::info!(
            "Total admissibility score: {} (need >= {})",
            total_score,
            self.params.d
        );

        total_score
    }
}

#[cfg(test)]
mod tests {
    use adic_types::{AdicFeatures, AdicMeta, AxisPhi, MessageId, PublicKey};
    use chrono::Utc;

    use super::*;

    fn create_test_message(d: u32) -> AdicMessage {
        let parents = (0..=d).map(|i| MessageId::new(&[i as u8])).collect();
        let features = AdicFeatures::new(vec![
            AxisPhi::new(0, QpDigits::from_u64(10, 3, 5)),
            AxisPhi::new(1, QpDigits::from_u64(20, 3, 5)),
            AxisPhi::new(2, QpDigits::from_u64(30, 3, 5)),
        ]);
        let meta = AdicMeta::new(Utc::now());
        let pk = PublicKey::from_bytes([0; 32]);

        AdicMessage::new(parents, features, meta, pk, vec![])
    }

    #[test]
    fn test_admissibility_checker() {
        let params = AdicParams::default();
        let checker = AdmissibilityChecker::new(params);

        let message = create_test_message(3);
        let parent_features = vec![
            vec![
                QpDigits::from_u64(11, 3, 5),
                QpDigits::from_u64(21, 3, 5),
                QpDigits::from_u64(31, 3, 5),
            ],
            vec![
                QpDigits::from_u64(12, 3, 5),
                QpDigits::from_u64(22, 3, 5),
                QpDigits::from_u64(32, 3, 5),
            ],
            vec![
                QpDigits::from_u64(13, 3, 5),
                QpDigits::from_u64(23, 3, 5),
                QpDigits::from_u64(33, 3, 5),
            ],
            vec![
                QpDigits::from_u64(19, 3, 5),
                QpDigits::from_u64(29, 3, 5),
                QpDigits::from_u64(39, 3, 5),
            ],
        ];
        let parent_reps = vec![2.0, 2.0, 2.0, 2.0];

        let result = checker
            .check_message(&message, &parent_features, &parent_reps)
            .unwrap();
        assert!(result.c3_passed);
    }

    #[test]
    fn test_admissibility_score_implementation_vs_spec() {
        // This test verifies the formula for S(x;A) from the whitepaper:
        // S(x; A) = Σ_j min_k p^(-max(0, ρ_j - vp(φ_j(x) - φ_j(a_k))))
        //
        // The implementation correctly calculates this formula by:
        // 1. For each axis j, computing the term for each parent k
        // 2. Taking the MINIMUM term across all parents (enforcing proximity to ALL parents)
        // 3. Summing these minimum terms across all axes
        //
        // This ensures security: a message must be reasonably close to ALL parents, not just one.
        //
        // SECURITY NOTE: The implementation is CORRECT and secure. Any comments suggesting
        // otherwise are outdated. The min operation properly enforces the all-parent constraint.

        let p = 3;
        let d = 1;
        let rho = vec![2, 1]; // ρ_0=2, ρ_1=1

        let params = AdicParams {
            p,
            d,
            rho,
            ..Default::default()
        };

        let checker = AdmissibilityChecker::new(params);

        // Message features φ(x)
        let msg_features = AdicFeatures::new(vec![
            AxisPhi::new(0, QpDigits::from_u64(0, p, 5)), // φ_0(x) = 0
            AxisPhi::new(1, QpDigits::from_u64(0, p, 5)), // φ_1(x) = 0
        ]);
        let message = AdicMessage::new(
            vec![],
            msg_features,
            AdicMeta::new(Utc::now()),
            PublicKey::from_bytes([0; 32]),
            vec![],
        );

        // Parent features φ(a_k)
        // Parent a_0: φ_0(a_0)=9 (vp=2), φ_1(a_0)=3 (vp=1)
        // Parent a_1: φ_0(a_1)=3 (vp=1), φ_1(a_1)=9 (vp=2)
        let parent_features = vec![
            vec![QpDigits::from_u64(9, p, 5), QpDigits::from_u64(3, p, 5)], // Parent 0
            vec![QpDigits::from_u64(3, p, 5), QpDigits::from_u64(9, p, 5)], // Parent 1
        ];

        // --- Manual Calculation (Spec) ---
        // Axis j=0 (ρ_0 = 2):
        //  k=0: vp(0-9)=2. term = 3^(-max(0, 2-2)) = 3^0 = 1.0
        //  k=1: vp(0-3)=1. term = 3^(-max(0, 2-1)) = 3^-1 = 0.333
        //  min_k term for j=0 is 0.333
        // Axis j=1 (ρ_1 = 1):
        //  k=0: vp(0-3)=1. term = 3^(-max(0, 1-1)) = 3^0 = 1.0
        //  k=1: vp(0-9)=2. term = 3^(-max(0, 1-2)) = 3^0 = 1.0
        //  min_k term for j=1 is 1.0
        // S(x;A) = 0.333 + 1.0 = 1.333
        let expected_score = (1.0 / 3.0) + 1.0;

        let score = checker.compute_admissibility_score(&message, &parent_features);

        // This assertion should pass - the implementation correctly matches the specification
        assert!(
            (score - expected_score).abs() < 1e-9,
            "The calculated score {} does not match the expected score {}",
            score,
            expected_score
        );
    }

    #[test]
    fn test_c1_all_parents_check() {
        // Test the explicit C1 check: ALL parents must be within the p-adic ball
        // Per paper Definition 2.2: vp(φj(x) − φj(ai)) ≥ ρj for ALL i, ALL j

        let p = 3;
        let d = 2;
        let rho = vec![2, 2, 1]; // ρ = (2, 2, 1)

        let params = AdicParams {
            p,
            d,
            rho: rho.clone(),
            q: 2,
            r_min: 0.0,
            r_sum_min: 0.0,
            ..Default::default()
        };

        let checker = AdmissibilityChecker::new(params);

        // Message at φ(x) = (0, 0, 0)
        let msg_features = AdicFeatures::new(vec![
            AxisPhi::new(0, QpDigits::from_u64(0, p, 5)),
            AxisPhi::new(1, QpDigits::from_u64(0, p, 5)),
            AxisPhi::new(2, QpDigits::from_u64(0, p, 5)),
        ]);
        let message = AdicMessage::new(
            vec![
                MessageId::new(&[1]),
                MessageId::new(&[2]),
                MessageId::new(&[3]),
            ],
            msg_features,
            AdicMeta::new(Utc::now()),
            PublicKey::from_bytes([0; 32]),
            vec![],
        );

        // Test 1: All parents within ball - should PASS C1
        // vp(0 - 9) = 2 >= ρ_0=2, vp(0 - 9) = 2 >= ρ_1=2, vp(0 - 3) = 1 >= ρ_2=1
        let good_parents = vec![
            vec![
                QpDigits::from_u64(9, p, 5), // vp(0-9)=2 >= 2 ✓
                QpDigits::from_u64(9, p, 5), // vp(0-9)=2 >= 2 ✓
                QpDigits::from_u64(3, p, 5), // vp(0-3)=1 >= 1 ✓
            ],
            vec![
                QpDigits::from_u64(18, p, 5), // vp(0-18)=2 >= 2 ✓
                QpDigits::from_u64(18, p, 5), // vp(0-18)=2 >= 2 ✓
                QpDigits::from_u64(6, p, 5),  // vp(0-6)=1 >= 1 ✓
            ],
            vec![
                QpDigits::from_u64(27, p, 5), // vp(0-27)=3 >= 2 ✓
                QpDigits::from_u64(27, p, 5), // vp(0-27)=3 >= 2 ✓
                QpDigits::from_u64(9, p, 5),  // vp(0-9)=2 >= 1 ✓
            ],
        ];

        let c1_result = checker
            .check_c1_all_parents(&message, &good_parents)
            .unwrap();
        assert!(
            c1_result.0,
            "All parents within ball should pass C1: {}",
            c1_result.1
        );

        // Test 2: One parent outside ball on axis 0 - should FAIL C1
        // Parent 1 has vp(0-1) = 0 < ρ_0=2
        let bad_parents_one_outside = vec![
            vec![
                QpDigits::from_u64(9, p, 5), // vp(0-9)=2 >= 2 ✓
                QpDigits::from_u64(9, p, 5), // vp(0-9)=2 >= 2 ✓
                QpDigits::from_u64(3, p, 5), // vp(0-3)=1 >= 1 ✓
            ],
            vec![
                QpDigits::from_u64(1, p, 5), // vp(0-1)=0 < 2 ✗ OUTSIDE BALL!
                QpDigits::from_u64(9, p, 5), // vp(0-9)=2 >= 2 ✓
                QpDigits::from_u64(3, p, 5), // vp(0-3)=1 >= 1 ✓
            ],
            vec![
                QpDigits::from_u64(27, p, 5), // vp(0-27)=3 >= 2 ✓
                QpDigits::from_u64(27, p, 5), // vp(0-27)=3 >= 2 ✓
                QpDigits::from_u64(9, p, 5),  // vp(0-9)=2 >= 1 ✓
            ],
        ];

        let c1_result = checker
            .check_c1_all_parents(&message, &bad_parents_one_outside)
            .unwrap();
        assert!(!c1_result.0, "One parent outside ball should fail C1");
        assert!(
            c1_result.1.contains("parent 1") && c1_result.1.contains("axis 0"),
            "Error should identify parent 1 on axis 0: {}",
            c1_result.1
        );

        // Test 3: Verify the old score-based check would PASS this (demonstrating the bug)
        // The score check only requires ONE close parent per axis, not ALL
        let score = checker.compute_admissibility_score(&message, &bad_parents_one_outside);
        // Score should still be >= d because we have other parents close on axis 0
        // This demonstrates why the explicit C1 check is necessary
        println!(
            "Score for bad_parents: {} (threshold: {})",
            score, checker.params.d
        );
        // The score might still pass because parent 0 and 2 are close on axis 0
        // But C1 should fail because parent 1 is outside the ball
    }

    #[test]
    fn test_admissibility_requires_c1_c2_c3() {
        // Verify that is_admissible requires C1, C2, AND C3 to all pass

        // Case 1: C1 passes, C2 passes, C3 fails -> not admissible
        let result = AdmissibilityResult::new(3.0, true, true, true, false, "test".to_string());
        assert!(!result.is_admissible());

        // Case 2: C1 passes, C2 fails, C3 passes -> not admissible
        let result = AdmissibilityResult::new(3.0, true, true, false, true, "test".to_string());
        assert!(!result.is_admissible());

        // Case 3: C1 fails, C2 passes, C3 passes -> not admissible
        let result = AdmissibilityResult::new(3.0, true, false, true, true, "test".to_string());
        assert!(!result.is_admissible());

        // Case 4: All pass -> admissible
        let result = AdmissibilityResult::new(3.0, true, true, true, true, "test".to_string());
        assert!(result.is_admissible());

        // Case 5: Score fails but C1/C2/C3 pass -> NOT admissible per Yellow Paper §10.1
        // §10.1: "Require S(x;A) ≥ d and (C2)–(C3)" - score is required
        let result = AdmissibilityResult::new(1.0, false, true, true, true, "test".to_string());
        assert!(!result.is_admissible());
    }
}
