#![no_main]

use libfuzzer_sys::fuzz_target;
use arbitrary::Arbitrary;
use adic_crypto::standard_crypto::{StandardCrypto, StandardKeyExchange};

/// Fuzz input for encryption operations
#[derive(Debug, Arbitrary)]
struct FuzzInput {
    /// Plaintext to encrypt
    plaintext: Vec<u8>,
    /// Key bytes (may not be valid)
    key_bytes: [u8; 32],
    /// Ciphertext to decrypt (may be malformed)
    ciphertext: Vec<u8>,
    /// Whether to test key exchange
    test_key_exchange: bool,
    /// Peer public key bytes for key exchange
    peer_public_key: [u8; 32],
}

fuzz_target!(|input: FuzzInput| {
    // Limit plaintext size to prevent OOM
    let plaintext: Vec<u8> = input.plaintext.iter().take(65536).copied().collect();

    let crypto = StandardCrypto::new();

    // Test case 1: Encrypt with fuzzed key
    {
        let result = crypto.encrypt(&plaintext, &input.key_bytes);
        // Encryption should always succeed with valid key length
        if let Ok(ciphertext) = result {
            // Try to decrypt what we just encrypted
            let decrypted = crypto.decrypt(&ciphertext, &input.key_bytes);
            // Should succeed and match original
            if let Ok(decrypted_plaintext) = decrypted {
                assert_eq!(decrypted_plaintext, plaintext);
            }
        }
    }

    // Test case 2: Decrypt arbitrary ciphertext (should handle gracefully)
    {
        // Should not panic even with malformed ciphertext
        let _ = crypto.decrypt(&input.ciphertext, &input.key_bytes);
    }

    // Test case 3: Decrypt ciphertext that's too short
    {
        for len in [0, 1, 5, 11] {
            let short_ciphertext = vec![0u8; len];
            // Should return error, not panic
            let result = crypto.decrypt(&short_ciphertext, &input.key_bytes);
            assert!(result.is_err());
        }
    }

    // Test case 4: Key exchange
    if input.test_key_exchange {
        let alice = StandardKeyExchange::new();
        let bob = StandardKeyExchange::new();

        // Get public keys
        let alice_public = alice.public_key();
        let bob_public = bob.public_key();

        // Compute shared secrets
        let alice_shared = alice.compute_shared_secret(&bob_public);
        let bob_shared = bob.compute_shared_secret(&alice_public);

        // Should produce same shared secret
        if let (Ok(a), Ok(b)) = (alice_shared, bob_shared) {
            assert_eq!(a, b, "DH key exchange should produce same shared secret");
        }

        // Test with arbitrary peer public key (may be invalid point)
        let test_exchange = StandardKeyExchange::new();
        // This should handle invalid public keys gracefully
        let _ = test_exchange.compute_shared_secret(&input.peer_public_key);
    }

    // Test case 5: Hash function (should never panic)
    {
        let _ = crypto.hash(&plaintext);
        let _ = crypto.hash(&[]);
        let _ = crypto.hash(&input.ciphertext);
    }
});
