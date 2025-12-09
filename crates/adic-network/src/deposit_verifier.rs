use std::sync::Arc;

use adic_consensus::DepositManager;
use adic_types::PublicKey;
use async_trait::async_trait;
use chrono::Utc;
use libp2p::PeerId;
use sha2::{Digest, Sha256};

use crate::transport::{PowChallengeMessage, PowResponse};

/// Default challenge expiration time in seconds
const DEFAULT_CHALLENGE_EXPIRATION_SECS: i64 = 30;

/// Base PoW difficulty (leading zero bits)
const BASE_POW_DIFFICULTY: u8 = 8;

/// Maximum PoW difficulty (leading zero bits)
const MAX_POW_DIFFICULTY: u8 = 20;

#[async_trait]
pub trait DepositVerifier: Send + Sync {
    /// Verify that a peer has made a valid deposit
    async fn verify_deposit(&self, peer_id: &PeerId, proof: &[u8]) -> bool;

    /// Generate a proof-of-work challenge for the peer
    async fn generate_pow_challenge(&self) -> Vec<u8>;

    /// Verify the peer's response to the PoW challenge
    async fn verify_pow_response(&self, challenge: &[u8], response: &[u8]) -> bool;
}

/// Real implementation of deposit verification for peer connections
pub struct RealDepositVerifier {
    deposit_manager: Arc<DepositManager>,
    pow_difficulty: u8, // Number of leading zeros required in PoW
}

impl RealDepositVerifier {
    pub fn new(deposit_manager: Arc<DepositManager>) -> Self {
        Self {
            deposit_manager,
            pow_difficulty: BASE_POW_DIFFICULTY,
        }
    }

    pub fn with_difficulty(deposit_manager: Arc<DepositManager>, difficulty: u8) -> Self {
        Self {
            deposit_manager,
            pow_difficulty: difficulty.min(MAX_POW_DIFFICULTY),
        }
    }

    fn verify_pow_hash(&self, hash: &[u8]) -> bool {
        Self::verify_pow_hash_with_difficulty(hash, self.pow_difficulty)
    }

    /// Verify a hash meets a specific difficulty requirement
    fn verify_pow_hash_with_difficulty(hash: &[u8], difficulty: u8) -> bool {
        if hash.is_empty() {
            return false;
        }

        // Check if hash has required number of leading zero bits
        let mut zero_bits = 0;
        for byte in hash {
            if *byte == 0 {
                zero_bits += 8;
            } else {
                // Count leading zeros in this byte
                zero_bits += byte.leading_zeros() as u8;
                break;
            }
        }

        zero_bits >= difficulty
    }

    /// Calculate adaptive PoW difficulty based on network conditions
    ///
    /// Scales difficulty based on:
    /// - Network saturation (connected peers / max peers)
    /// - Recent connection rate (anti-DoS)
    pub fn calculate_adaptive_difficulty(
        connected_peers: usize,
        max_peers: usize,
        recent_connection_rate: f64,
    ) -> u8 {
        // Calculate network saturation (0.0 to 1.0)
        let saturation = if max_peers > 0 {
            (connected_peers as f64 / max_peers as f64).min(1.0)
        } else {
            0.0
        };

        // Additional difficulty based on high connection rate (anti-DoS)
        let rate_penalty = if recent_connection_rate > 10.0 {
            4u8 // +4 bits if high connection rate
        } else if recent_connection_rate > 5.0 {
            2u8 // +2 bits if moderate connection rate
        } else {
            0u8
        };

        // Scale difficulty: base + (8 * saturation) + rate_penalty
        // At full saturation with no rate penalty: 8 + 8 = 16 bits
        // At full saturation with high rate: 8 + 8 + 4 = 20 bits
        let scaled_difficulty = BASE_POW_DIFFICULTY + (8.0 * saturation) as u8 + rate_penalty;

        scaled_difficulty.min(MAX_POW_DIFFICULTY)
    }

    /// Generate a signed PoW challenge message
    ///
    /// The challenge is signed by the responder to prevent replay attacks.
    /// The signature binds the challenge to the responder's identity.
    pub fn generate_signed_pow_challenge(
        &self,
        responder_keypair: &adic_crypto::Keypair,
        difficulty: u8,
    ) -> PowChallengeMessage {
        use rand::Rng;
        let mut rng = rand::thread_rng();

        // Generate 32-byte random challenge
        let mut challenge = vec![0u8; 32];
        rng.fill(&mut challenge[..]);

        // Set expiration time
        let expires_at = Utc::now().timestamp() + DEFAULT_CHALLENGE_EXPIRATION_SECS;

        // Create message to sign: challenge || difficulty || expires_at
        let mut sign_data = challenge.clone();
        sign_data.push(difficulty);
        sign_data.extend_from_slice(&expires_at.to_be_bytes());

        // Sign the challenge data
        let signature = responder_keypair.sign(&sign_data);
        let responder_public_key = responder_keypair.public_key().as_bytes().to_vec();

        PowChallengeMessage {
            challenge,
            difficulty,
            expires_at,
            responder_signature: signature.as_bytes().to_vec(),
            responder_public_key,
        }
    }

    /// Verify a signed PoW challenge from a responder
    ///
    /// Checks:
    /// 1. Challenge has not expired
    /// 2. Signature is valid from the claimed public key
    pub fn verify_signed_pow_challenge(challenge: &PowChallengeMessage) -> bool {
        // Check expiration
        let now = Utc::now().timestamp();
        if now > challenge.expires_at {
            tracing::warn!(
                expires_at = challenge.expires_at,
                now = now,
                "PoW challenge has expired"
            );
            return false;
        }

        // Verify signature length
        if challenge.responder_signature.len() != 64 {
            tracing::warn!("Invalid signature length in PoW challenge");
            return false;
        }

        if challenge.responder_public_key.len() != 32 {
            tracing::warn!("Invalid public key length in PoW challenge");
            return false;
        }

        // Reconstruct signed message
        let mut sign_data = challenge.challenge.clone();
        sign_data.push(challenge.difficulty);
        sign_data.extend_from_slice(&challenge.expires_at.to_be_bytes());

        // Verify signature
        let mut pk_bytes = [0u8; 32];
        pk_bytes.copy_from_slice(&challenge.responder_public_key);

        let mut sig_bytes = [0u8; 64];
        sig_bytes.copy_from_slice(&challenge.responder_signature);

        adic_crypto::standard_crypto::verify_signature(&pk_bytes, &sign_data, &sig_bytes).is_ok()
    }

    /// Verify a PoW response with expiration and difficulty checks
    pub fn verify_pow_response_v2(
        &self,
        challenge: &PowChallengeMessage,
        response: &PowResponse,
    ) -> bool {
        // Check challenge hasn't expired
        let now = Utc::now().timestamp();
        if now > challenge.expires_at {
            tracing::warn!("PoW challenge expired during verification");
            return false;
        }

        // Check challenge matches
        if response.challenge != challenge.challenge {
            tracing::warn!("PoW response challenge mismatch");
            return false;
        }

        // Verify the hash
        let mut hasher = Sha256::new();
        hasher.update(&response.challenge);
        hasher.update(response.nonce.to_be_bytes());
        let computed_hash = hasher.finalize();

        // Verify computed hash matches what was claimed
        if response.computed_hash != computed_hash.as_slice() {
            tracing::warn!("PoW response hash mismatch");
            return false;
        }

        // Verify difficulty requirement
        Self::verify_pow_hash_with_difficulty(&computed_hash, challenge.difficulty)
    }

    /// Compute a valid PoW nonce for a challenge
    ///
    /// Returns None if unable to find a valid nonce within max_iterations
    pub fn compute_pow_nonce(
        challenge: &[u8],
        difficulty: u8,
        max_iterations: u64,
    ) -> Option<PowResponse> {
        for nonce in 0..max_iterations {
            let mut hasher = Sha256::new();
            hasher.update(challenge);
            hasher.update(nonce.to_be_bytes());
            let hash = hasher.finalize();

            if Self::verify_pow_hash_with_difficulty(&hash, difficulty) {
                return Some(PowResponse {
                    challenge: challenge.to_vec(),
                    nonce,
                    computed_hash: hash.to_vec(),
                });
            }
        }
        None
    }
}

#[async_trait]
impl DepositVerifier for RealDepositVerifier {
    async fn verify_deposit(&self, _peer_id: &PeerId, proof: &[u8]) -> bool {
        // Proof should contain:
        // - PublicKey (32 bytes)
        // - MessageId (32 bytes)
        // - Signature (64 bytes)

        if proof.len() < 128 {
            return false;
        }

        // Extract components from proof
        let mut pubkey_bytes = [0u8; 32];
        pubkey_bytes.copy_from_slice(&proof[0..32]);
        let pubkey = PublicKey::from_bytes(pubkey_bytes);

        let mut message_id_bytes = [0u8; 32];
        message_id_bytes.copy_from_slice(&proof[32..64]);
        let message_id = adic_types::MessageId::from_bytes(message_id_bytes);

        // Verify that the peer has an escrowed deposit
        if let Some(proposer) = self.deposit_manager.get_proposer(&message_id).await {
            // Verify the public key matches
            if proposer.as_bytes() != pubkey.as_bytes() {
                return false;
            }

            // Verify deposit is in escrowed state
            if let Some(state) = self.deposit_manager.get_state(&message_id).await {
                return state == adic_consensus::DepositState::Escrowed;
            }
        }

        false
    }

    async fn generate_pow_challenge(&self) -> Vec<u8> {
        // Generate a random challenge
        use rand::Rng;
        let mut rng = rand::thread_rng();
        let mut challenge = vec![0u8; 32];
        rng.fill(&mut challenge[..]);
        challenge
    }

    async fn verify_pow_response(&self, challenge: &[u8], response: &[u8]) -> bool {
        // Response should be a nonce that when hashed with challenge produces required difficulty
        if response.len() < 8 {
            return false;
        }

        // Compute hash of challenge + response
        let mut hasher = Sha256::new();
        hasher.update(challenge);
        hasher.update(response);
        let hash = hasher.finalize();

        // Verify the hash meets difficulty requirement
        self.verify_pow_hash(&hash)
    }
}

#[cfg(test)]
mod tests {
    use adic_consensus::DEFAULT_DEPOSIT_AMOUNT;

    use super::*;

    #[test]
    fn test_pow_hash_verification() {
        let deposit_manager = Arc::new(DepositManager::new(DEFAULT_DEPOSIT_AMOUNT));
        let verifier = RealDepositVerifier::with_difficulty(deposit_manager, 8);

        // Hash with 1 leading zero byte (8 bits)
        let hash1 = vec![0x00, 0xFF, 0xFF, 0xFF];
        assert!(verifier.verify_pow_hash(&hash1));

        // Hash with no leading zeros
        let hash2 = vec![0xFF, 0xFF, 0xFF, 0xFF];
        assert!(!verifier.verify_pow_hash(&hash2));

        // Hash with 2 leading zero bytes (16 bits)
        let verifier2 = RealDepositVerifier::with_difficulty(
            Arc::new(DepositManager::new(DEFAULT_DEPOSIT_AMOUNT)),
            16,
        );
        let hash3 = vec![0x00, 0x00, 0xFF, 0xFF];
        assert!(verifier2.verify_pow_hash(&hash3));
        assert!(!verifier2.verify_pow_hash(&hash1)); // Only 8 bits, need 16
    }

    #[tokio::test]
    async fn test_pow_challenge_and_response() {
        let deposit_manager = Arc::new(DepositManager::new(DEFAULT_DEPOSIT_AMOUNT));
        let verifier = RealDepositVerifier::with_difficulty(deposit_manager, 8);

        let challenge = verifier.generate_pow_challenge().await;
        assert_eq!(challenge.len(), 32);

        // Find a valid nonce (simplified for testing)
        let mut nonce = 0u64;
        loop {
            let response = nonce.to_be_bytes().to_vec();
            let mut hasher = Sha256::new();
            hasher.update(&challenge);
            hasher.update(&response);
            let hash = hasher.finalize();

            if hash[0] == 0 {
                // Found valid nonce
                assert!(verifier.verify_pow_response(&challenge, &response).await);
                break;
            }

            nonce += 1;
            if nonce > 100000 {
                panic!("Could not find valid nonce in reasonable time");
            }
        }
    }

    #[tokio::test]
    async fn test_deposit_verification() {
        let deposit_manager = Arc::new(DepositManager::new(DEFAULT_DEPOSIT_AMOUNT));
        let verifier = RealDepositVerifier::new(deposit_manager.clone());

        // Create a test deposit
        let message_id = adic_types::MessageId::new(b"test_message");
        let proposer = PublicKey::from_bytes([1; 32]);

        // Escrow the deposit
        deposit_manager.escrow(message_id, proposer).await.unwrap();

        // Create valid proof
        let mut proof = Vec::new();
        proof.extend_from_slice(proposer.as_bytes());
        proof.extend_from_slice(message_id.as_bytes());
        proof.extend_from_slice(&[0u8; 64]); // Dummy signature

        let peer_id = PeerId::random();
        assert!(verifier.verify_deposit(&peer_id, &proof).await);

        // Invalid proof (wrong length)
        assert!(!verifier.verify_deposit(&peer_id, &[0u8; 10]).await);

        // Invalid proof (wrong proposer)
        let mut wrong_proof = Vec::new();
        wrong_proof.extend_from_slice(&[2u8; 32]); // Wrong pubkey
        wrong_proof.extend_from_slice(message_id.as_bytes());
        wrong_proof.extend_from_slice(&[0u8; 64]);
        assert!(!verifier.verify_deposit(&peer_id, &wrong_proof).await);
    }
}
