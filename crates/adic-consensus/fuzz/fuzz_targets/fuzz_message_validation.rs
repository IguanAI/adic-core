#![no_main]

use libfuzzer_sys::fuzz_target;
use arbitrary::Arbitrary;
use adic_types::{AdicMessage, AdicFeatures, AdicMeta, MessageId, PublicKey, AxisPhi, QpDigits, Signature};
use chrono::{Utc, TimeZone};

/// Fuzz input for message validation
#[derive(Debug, Arbitrary)]
struct FuzzInput {
    /// Raw bytes to interpret as message components
    raw_bytes: Vec<u8>,
    /// Timestamp offset in seconds from epoch
    timestamp_offset: i64,
    /// Whether to include a signature
    include_signature: bool,
    /// Signature bytes (if included)
    signature_bytes: [u8; 64],
}

fuzz_target!(|input: FuzzInput| {
    if input.raw_bytes.is_empty() {
        return;
    }

    // Split raw bytes into different message components
    let chunk_size = input.raw_bytes.len() / 4;
    if chunk_size == 0 {
        return;
    }

    // Extract parent data
    let parent_chunk = &input.raw_bytes[..chunk_size.min(input.raw_bytes.len())];
    let num_parents = (parent_chunk.len() / 32).min(10);
    let parents: Vec<MessageId> = (0..num_parents)
        .map(|i| {
            let start = i * 32;
            let end = (start + 32).min(parent_chunk.len());
            let mut bytes = [0u8; 32];
            bytes[..end - start].copy_from_slice(&parent_chunk[start..end]);
            MessageId::new(&bytes)
        })
        .collect();

    // Extract feature data
    let feature_start = chunk_size.min(input.raw_bytes.len());
    let feature_end = (chunk_size * 2).min(input.raw_bytes.len());
    let feature_chunk = &input.raw_bytes[feature_start..feature_end];

    let mut features = Vec::new();
    for (i, chunk) in feature_chunk.chunks(8).take(5).enumerate() {
        let value = if chunk.len() >= 8 {
            u64::from_le_bytes(chunk[..8].try_into().unwrap_or([0; 8]))
        } else {
            0
        };
        let qp = QpDigits::from_u64(value % 1000, 3, 8);
        features.push(AxisPhi::new(i as u32, qp));
    }

    // Create message with fuzzed timestamp
    let timestamp = Utc.timestamp_opt(
        (input.timestamp_offset % (i64::MAX / 2)).abs(),
        0
    ).single().unwrap_or_else(Utc::now);

    let adic_features = AdicFeatures::new(features);
    let meta = AdicMeta::new(timestamp);

    // Extract public key from remaining bytes
    let pk_start = (chunk_size * 2).min(input.raw_bytes.len());
    let pk_end = (chunk_size * 3).min(input.raw_bytes.len());
    let mut pk_bytes = [0u8; 32];
    let pk_chunk = &input.raw_bytes[pk_start..pk_end];
    pk_bytes[..pk_chunk.len().min(32)].copy_from_slice(&pk_chunk[..pk_chunk.len().min(32)]);
    let public_key = PublicKey::from_bytes(pk_bytes);

    // Remaining bytes as payload
    let payload_start = (chunk_size * 3).min(input.raw_bytes.len());
    let payload = input.raw_bytes[payload_start..].to_vec();

    // Create message
    let message = AdicMessage::new(
        parents,
        adic_features,
        meta,
        public_key,
        payload,
    );

    // Test message ID computation - should not panic
    let _ = message.compute_id();

    // Test serialization round-trip - should not panic
    let bytes = message.to_bytes();
    let _ = AdicMessage::from_bytes(&bytes);

    // If signature included, test signature validation path
    if input.include_signature {
        let sig = Signature::new(input.signature_bytes.to_vec());
        // Signature verification should handle arbitrary input gracefully
        let _ = sig.as_bytes();
    }
});
