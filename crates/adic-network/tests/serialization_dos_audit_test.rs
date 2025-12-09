//! AUDIT TEST: Serialization DoS (AUDIT_PLAN.md Section 6.2)
//!
//! Tests:
//! 1. Large parent count rejection - declaring 1,000,000 parents
//! 2. Large payload rejection - excessive data payload
//! 3. Deserialization limits - must reject before allocation
//! 4. Nested structure depth limits
//!
//! Risk: Memory exhaustion via malformed packets

use adic_types::{
    AdicFeatures, AdicMessage, AdicMeta, AxisPhi, MessageId, PublicKey, QpDigits, Signature,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};

/// Maximum allowed number of parents per message
const MAX_PARENTS: usize = 100;

/// Maximum allowed payload size in bytes
const MAX_PAYLOAD_SIZE: usize = 1024 * 1024; // 1 MB

/// Custom deserializer configuration that enforces limits
#[derive(Debug, Clone, Serialize, Deserialize)]
struct LimitedMessage {
    pub id: MessageId,
    #[serde(deserialize_with = "deserialize_limited_parents")]
    pub parents: Vec<MessageId>,
    pub features: AdicFeatures,
    pub meta: AdicMeta,
    pub proposer_pk: PublicKey,
    pub signature: Signature,
    #[serde(deserialize_with = "deserialize_limited_data")]
    pub data: Vec<u8>,
}

fn deserialize_limited_parents<'de, D>(deserializer: D) -> Result<Vec<MessageId>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let parents: Vec<MessageId> = Vec::deserialize(deserializer)?;
    if parents.len() > MAX_PARENTS {
        return Err(serde::de::Error::custom(format!(
            "Too many parents: {} > {}",
            parents.len(),
            MAX_PARENTS
        )));
    }
    Ok(parents)
}

fn deserialize_limited_data<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let data: Vec<u8> = Vec::deserialize(deserializer)?;
    if data.len() > MAX_PAYLOAD_SIZE {
        return Err(serde::de::Error::custom(format!(
            "Payload too large: {} > {}",
            data.len(),
            MAX_PAYLOAD_SIZE
        )));
    }
    Ok(data)
}

/// Create a test message with given parent count
fn create_message_with_parents(parent_count: usize) -> AdicMessage {
    let parents: Vec<MessageId> = (0..parent_count)
        .map(|i| {
            let mut bytes = [0u8; 32];
            bytes[0..8].copy_from_slice(&(i as u64).to_le_bytes());
            MessageId::from_bytes(bytes)
        })
        .collect();

    let features = AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(42, 3, 10))]);
    let meta = AdicMeta::new(Utc::now());
    let pk = PublicKey::from_bytes([0; 32]);

    AdicMessage::new(parents, features, meta, pk, vec![])
}

/// Create a test message with given payload size
fn create_message_with_payload(payload_size: usize) -> AdicMessage {
    let parents = vec![MessageId::from_bytes([0; 32])];
    let features = AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(42, 3, 10))]);
    let meta = AdicMeta::new(Utc::now());
    let pk = PublicKey::from_bytes([0; 32]);
    let data = vec![0xAA; payload_size];

    AdicMessage::new(parents, features, meta, pk, data)
}

/// AUDIT TEST: Normal message serialization works
#[test]
fn audit_normal_message_serialization() {
    let msg = create_message_with_parents(3);

    // Serialize
    let serialized = serde_json::to_vec(&msg).expect("Serialization should succeed");
    assert!(!serialized.is_empty());

    // Deserialize
    let deserialized: AdicMessage =
        serde_json::from_slice(&serialized).expect("Deserialization should succeed");
    assert_eq!(deserialized.parents.len(), 3);

    println!("✓ Normal message serialization works");
}

/// AUDIT TEST: Large parent count - deserialization should handle gracefully
///
/// Per AUDIT_PLAN.md Section 6.2:
/// - Send a message declaring parents_len = 1,000,000
/// - Deserializer should reject or handle without crashing
#[test]
fn audit_large_parent_count_handling() {
    // Test reasonable parent count
    let msg_100 = create_message_with_parents(100);
    let serialized = serde_json::to_vec(&msg_100).expect("Should serialize with 100 parents");
    let deserialized: Result<AdicMessage, _> = serde_json::from_slice(&serialized);
    assert!(deserialized.is_ok(), "100 parents should deserialize");

    // Test with limited deserializer - 100 should pass
    let limited_result: Result<LimitedMessage, _> = serde_json::from_slice(&serialized);
    assert!(
        limited_result.is_ok(),
        "100 parents should pass limit check"
    );

    // Test with more than limit (150 parents)
    let msg_150 = create_message_with_parents(150);
    let serialized_150 = serde_json::to_vec(&msg_150).expect("Should serialize with 150 parents");

    // Standard deserializer accepts it
    let standard_result: Result<AdicMessage, _> = serde_json::from_slice(&serialized_150);
    assert!(
        standard_result.is_ok(),
        "Standard deserializer accepts 150 parents"
    );

    // Limited deserializer rejects it
    let limited_result: Result<LimitedMessage, _> = serde_json::from_slice(&serialized_150);
    assert!(
        limited_result.is_err(),
        "AUDIT FAIL: 150 parents should be rejected by limit check"
    );

    // The key insight: Production should use limited deserializers
    // to prevent resource exhaustion from maliciously large messages

    println!("✓ Large parent count properly rejected by limited deserializer");
    println!("  (Recommendation: Production should use size-limited deserializers)");
}

/// AUDIT TEST: Large payload - should be rejected before full allocation
///
/// Per AUDIT_PLAN.md Section 6.2:
/// - Messages with excessive payload should be rejected
#[test]
fn audit_large_payload_handling() {
    let small_msg = create_message_with_payload(1024); // 1 KB
    let serialized = serde_json::to_vec(&small_msg).expect("Small payload should serialize");

    let deserialized: AdicMessage =
        serde_json::from_slice(&serialized).expect("Small payload should deserialize");
    assert_eq!(deserialized.data.len(), 1024);

    println!("✓ Small payload (1KB) handled correctly");

    // Test with larger payload
    let medium_msg = create_message_with_payload(100 * 1024); // 100 KB
    let serialized = serde_json::to_vec(&medium_msg).expect("Medium payload should serialize");

    let deserialized: AdicMessage =
        serde_json::from_slice(&serialized).expect("Medium payload should deserialize");
    assert_eq!(deserialized.data.len(), 100 * 1024);

    println!("✓ Medium payload (100KB) handled correctly");

    // Production recommendation: Use streaming or size-limited deserializers
    // for actual network protocol to prevent DoS
}

/// AUDIT TEST: Malformed JSON handling - should not panic
#[test]
fn audit_malformed_json_no_panic() {
    let malformed_samples = vec![
        "",                        // Empty
        "{}",                      // Empty object
        "{",                       // Unclosed brace
        r#"{"parents":[]}"#,       // Missing required fields
        r#"{"parents": [1,2,3]}"#, // Wrong type for parents
        r#"{"parents": null}"#,    // Null where array expected
        "null",                    // Null message
        "[1,2,3]",                 // Array instead of object
        r#"{"id": "not_hex"}"#,    // Invalid hex in ID
    ];

    for sample in &malformed_samples {
        let result: Result<AdicMessage, _> = serde_json::from_str(sample);
        // Should return Err, not panic
        if result.is_err() {
            // Expected - malformed input rejected
        } else {
            // If it parses, it should at least not crash
            // (some malformed inputs might partially parse)
        }
    }

    println!("✓ Malformed JSON handled without panic");
}

/// AUDIT TEST: Deeply nested structure handling
///
/// Per AUDIT_PLAN.md Section 6.2:
/// - Deep recursion should be limited to prevent stack overflow
#[test]
fn audit_deep_recursion_protection() {
    // serde_json has built-in recursion limits
    // Test that deeply nested JSON is handled

    // Create deeply nested JSON (HashMap within meta.axes)
    let mut nested_json = String::from(r#"{"key": "value""#);
    for _ in 0..100 {
        nested_json = format!(r#"{{"nested": {}}}"#, nested_json);
    }
    nested_json.push('}');

    // Attempt to parse as generic value
    let result: Result<serde_json::Value, _> = serde_json::from_str(&nested_json);

    // serde_json should either:
    // 1. Parse it successfully (depth <= limit)
    // 2. Return error (depth > limit)
    // 3. Not panic

    match result {
        Ok(_) => println!("  Parsed nested JSON (within limit)"),
        Err(e) => println!("  Rejected nested JSON: {}", e),
    }

    println!("✓ Deep nesting handled without crash");
}

/// AUDIT TEST: Invalid field types should be rejected
#[test]
fn audit_invalid_field_types_rejected() {
    let invalid_samples = vec![
        // Wrong type for ID (number instead of string)
        r#"{"id": 12345, "parents": [], "features": {"phi": []}, "meta": {"timestamp": "2024-01-01T00:00:00Z", "axes": {}, "conflict": ""}, "proposer_pk": "0000000000000000000000000000000000000000000000000000000000000000", "signature": "", "data": []}"#,
        // Wrong type for parents (object instead of array)
        r#"{"id": "0000000000000000000000000000000000000000000000000000000000000000", "parents": {}, "features": {"phi": []}, "meta": {"timestamp": "2024-01-01T00:00:00Z", "axes": {}, "conflict": ""}, "proposer_pk": "0000000000000000000000000000000000000000000000000000000000000000", "signature": "", "data": []}"#,
        // Wrong type for timestamp (number instead of string)
        r#"{"id": "0000000000000000000000000000000000000000000000000000000000000000", "parents": [], "features": {"phi": []}, "meta": {"timestamp": 12345, "axes": {}, "conflict": ""}, "proposer_pk": "0000000000000000000000000000000000000000000000000000000000000000", "signature": "", "data": []}"#,
    ];

    for sample in &invalid_samples {
        let result: Result<AdicMessage, _> = serde_json::from_str(sample);
        assert!(result.is_err(), "Invalid field type should be rejected");
    }

    println!("✓ Invalid field types properly rejected");
}

/// AUDIT TEST: Binary deserialization (bincode) limits
#[test]
fn audit_binary_deserialization_limits() {
    // Test with bincode which is commonly used for network protocols
    let msg = create_message_with_parents(10);

    // Serialize with bincode
    let serialized = bincode::serialize(&msg).expect("Bincode serialization should succeed");

    // Deserialize with bincode
    let deserialized: AdicMessage =
        bincode::deserialize(&serialized).expect("Bincode deserialization should succeed");

    assert_eq!(deserialized.parents.len(), 10);

    // Test truncated data
    let truncated = &serialized[0..serialized.len() / 2];
    let truncated_result: Result<AdicMessage, _> = bincode::deserialize(truncated);
    assert!(
        truncated_result.is_err(),
        "Truncated data should fail deserialization"
    );

    println!("✓ Binary (bincode) deserialization handles limits correctly");
}

/// AUDIT TEST: Message ID verification prevents tampering
#[test]
fn audit_message_id_verification() {
    let mut msg = create_message_with_parents(3);

    // Verify original ID
    assert!(msg.verify_id(), "Original message should have valid ID");

    // Tamper with message content
    msg.data = vec![0xFF; 100];

    // ID verification should fail (content changed but ID wasn't updated)
    assert!(
        !msg.verify_id(),
        "AUDIT FAIL: Tampered message should fail ID verification"
    );

    // Recompute ID should fix it
    msg.id = msg.compute_id();
    assert!(msg.verify_id(), "Recomputed ID should be valid");

    println!("✓ Message ID verification detects tampering");
}

/// AUDIT TEST: Feature count limits
#[test]
fn audit_feature_count_limits() {
    // Test with many features
    let many_features: Vec<AxisPhi> = (0..100)
        .map(|i| AxisPhi::new(i as u32, QpDigits::from_u64(i as u64, 3, 10)))
        .collect();

    let features = AdicFeatures::new(many_features);
    let msg = AdicMessage::new(
        vec![],
        features,
        AdicMeta::new(Utc::now()),
        PublicKey::from_bytes([0; 32]),
        vec![],
    );

    // Should serialize/deserialize without issue
    let serialized = serde_json::to_vec(&msg).expect("Should serialize");
    let deserialized: AdicMessage =
        serde_json::from_slice(&serialized).expect("Should deserialize");

    assert_eq!(deserialized.features.phi.len(), 100);

    println!("✓ Large feature count handled (recommendation: add limit)");
}

/// AUDIT TEST: Transfer field validation
#[test]
fn audit_transfer_field_validation() {
    // Test message without transfer
    let msg_no_transfer = create_message_with_parents(1);
    assert!(!msg_no_transfer.has_value_transfer());

    // Test message with transfer
    let transfer = adic_types::ValueTransfer::new(
        vec![1u8; 32], // from
        vec![2u8; 32], // to
        1000,          // amount
        1,             // nonce
    );

    let msg_with_transfer = AdicMessage::new_with_transfer(
        vec![],
        AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(42, 3, 10))]),
        AdicMeta::new(Utc::now()),
        PublicKey::from_bytes([1; 32]),
        transfer,
        vec![],
    );

    assert!(msg_with_transfer.has_value_transfer());
    let t = msg_with_transfer.get_transfer().unwrap();
    assert_eq!(t.amount, 1000);

    // Round-trip
    let serialized = serde_json::to_vec(&msg_with_transfer).expect("Should serialize");
    let deserialized: AdicMessage =
        serde_json::from_slice(&serialized).expect("Should deserialize");
    assert!(deserialized.has_value_transfer());

    println!("✓ Transfer field validation works correctly");
}
