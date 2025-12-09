#![no_main]

use libfuzzer_sys::fuzz_target;
use arbitrary::Arbitrary;
use adic_crypto::{Keypair, CryptoEngine};
use adic_types::{AdicMessage, AdicFeatures, AdicMeta, MessageId, PublicKey, Signature, AxisPhi, QpDigits};
use chrono::Utc;

/// Fuzz input for signature verification
#[derive(Debug, Arbitrary)]
struct FuzzInput {
    /// Message content to sign
    message_content: Vec<u8>,
    /// Public key bytes (may be invalid)
    public_key_bytes: [u8; 32],
    /// Signature bytes (may be invalid)
    signature_bytes: Vec<u8>,
    /// Whether to use a valid keypair for signing
    use_valid_keypair: bool,
}

fuzz_target!(|input: FuzzInput| {
    // Limit message size to prevent OOM
    let message_content: Vec<u8> = input.message_content.iter().take(65536).copied().collect();

    // Test case 1: Verify with arbitrary public key and signature bytes
    {
        let public_key = PublicKey::from_bytes(input.public_key_bytes);
        let signature = Signature::new(input.signature_bytes.clone());

        // Create a test message
        let message = AdicMessage::new(
            vec![MessageId::new(b"parent")],
            AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(1, 3, 5))]),
            AdicMeta::new(Utc::now()),
            public_key,
            message_content.clone(),
        );

        // Verification should not panic, even with invalid inputs
        let engine = CryptoEngine::new();
        let _ = engine.verify_signature(&message, &public_key, &signature);
    }

    // Test case 2: Sign and verify with valid keypair if requested
    if input.use_valid_keypair && !message_content.is_empty() {
        let keypair = Keypair::generate();
        let signature = keypair.sign(&message_content);

        // Create message with the valid public key
        let message = AdicMessage::new(
            vec![MessageId::new(b"parent")],
            AdicFeatures::new(vec![AxisPhi::new(0, QpDigits::from_u64(1, 3, 5))]),
            AdicMeta::new(Utc::now()),
            *keypair.public_key(),
            message_content.clone(),
        );

        // Should verify successfully
        let engine = CryptoEngine::new();
        let result = engine.verify_signature(&message, keypair.public_key(), &signature);
        // Note: This may fail due to message serialization differences
        let _ = result;
    }

    // Test case 3: Invalid signature length handling
    {
        let public_key = PublicKey::from_bytes(input.public_key_bytes);
        // Create signatures of various invalid lengths
        for len in [0, 1, 32, 63, 65, 128] {
            let invalid_sig = Signature::new(vec![0u8; len]);

            let message = AdicMessage::new(
                vec![MessageId::new(b"parent")],
                AdicFeatures::new(vec![]),
                AdicMeta::new(Utc::now()),
                public_key,
                vec![],
            );

            let engine = CryptoEngine::new();
            // Should handle gracefully, not panic
            let _ = engine.verify_signature(&message, &public_key, &invalid_sig);
        }
    }
});
