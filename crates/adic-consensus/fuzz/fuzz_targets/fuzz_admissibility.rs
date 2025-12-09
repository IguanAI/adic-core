#![no_main]

use libfuzzer_sys::fuzz_target;
use arbitrary::Arbitrary;
use adic_consensus::admissibility::AdmissibilityChecker;
use adic_types::{AdicMessage, AdicFeatures, AdicMeta, MessageId, PublicKey, AxisPhi, QpDigits};
use chrono::Utc;

/// Fuzz input for admissibility checking
#[derive(Debug, Arbitrary)]
struct FuzzInput {
    /// Number of parent messages (0-10)
    num_parents: u8,
    /// Feature axis indices (up to 5)
    axis_indices: Vec<u8>,
    /// Feature values
    axis_values: Vec<u64>,
    /// Message payload size
    payload_size: u16,
    /// Random seed for public key
    pubkey_seed: [u8; 32],
}

fuzz_target!(|input: FuzzInput| {
    // Limit parents to reasonable range
    let num_parents = (input.num_parents % 10) as usize;

    // Create parent IDs
    let parents: Vec<MessageId> = (0..num_parents)
        .map(|i| MessageId::new(&[i as u8; 32]))
        .collect();

    // Create features from fuzz input
    let mut features = Vec::new();
    for (i, &axis_idx) in input.axis_indices.iter().take(5).enumerate() {
        let value = input.axis_values.get(i).copied().unwrap_or(0);
        // Use reasonable prime and precision
        let qp = QpDigits::from_u64(value, 3, 8);
        features.push(AxisPhi::new(axis_idx as u32, qp));
    }

    let adic_features = AdicFeatures::new(features);
    let meta = AdicMeta::new(Utc::now());
    let public_key = PublicKey::from_bytes(input.pubkey_seed);

    // Create payload with bounded size
    let payload_size = (input.payload_size as usize) % 65536;
    let payload = vec![0u8; payload_size];

    // Create message
    let message = AdicMessage::new(
        parents,
        adic_features,
        meta,
        public_key,
        payload,
    );

    // Run admissibility check - should not panic
    let checker = AdmissibilityChecker::default();
    let _ = checker.check_message(&message);
});
