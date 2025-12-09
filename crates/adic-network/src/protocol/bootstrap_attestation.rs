//! Bootstrap Attestation Protocol
//!
//! Handles the exchange and verification of BLS threshold attestations
//! for genesis trust. This protocol ensures nodes can verify that bootstrap
//! nodes have properly attested to the canonical genesis.
//!
//! # Protocol Flow
//!
//! 1. New node connects to bootstrap node
//! 2. Bootstrap node sends AttestationProof with threshold signature
//! 3. New node verifies signature using embedded public key set
//! 4. On success, bootstrap node is marked as trusted

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use adic_crypto::bls::{dst, BLSSignature, BLSThresholdSigner, ThresholdConfig};
use serde::{Deserialize, Serialize};
use threshold_crypto::PublicKeySet;
use tokio::sync::RwLock;
use tracing::{debug, info};

/// Genesis trust parameters (must match genesis_keys.rs in adic-node)
pub const GENESIS_IDENTITY_COUNT: usize = 4;
pub const GENESIS_THRESHOLD: usize = 3;

/// Canonical genesis hash (must match genesis.rs in adic-node)
pub const CANONICAL_GENESIS_HASH: &str =
    "e03dffb732c202021e35225771c033b1217b0e6241be360ad88f6d7ac43675f8";

/// Configuration for bootstrap attestation protocol
#[derive(Clone, Debug)]
pub struct BootstrapAttestationConfig {
    /// Whether to require attestation verification
    pub require_attestation: bool,
    /// Maximum age of attestation before requiring refresh (seconds)
    pub attestation_max_age_secs: u64,
    /// How often to refresh attestations from bootstrap nodes
    pub refresh_interval: Duration,
}

impl Default for BootstrapAttestationConfig {
    fn default() -> Self {
        Self {
            require_attestation: false, // Disabled by default for backward compatibility
            attestation_max_age_secs: 86400, // 24 hours
            refresh_interval: Duration::from_secs(3600), // 1 hour
        }
    }
}

/// Message types for attestation exchange
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AttestationMessage {
    /// Request attestation proof from a bootstrap node
    RequestAttestation {
        /// Genesis hash the requester expects
        expected_genesis_hash: String,
        /// Current epoch
        epoch: u64,
    },

    /// Attestation proof response
    AttestationProof {
        /// Genesis hash that was attested
        genesis_hash: String,
        /// Aggregated BLS threshold signature (hex)
        threshold_signature: String,
        /// Public key set for verification (hex)
        public_key_set_hex: String,
        /// Epoch of attestation
        epoch: u64,
        /// Timestamp when attestation was created
        attested_at: i64,
    },

    /// Error response
    AttestationError { code: u32, message: String },
}

/// Error codes for attestation protocol
pub mod error_codes {
    pub const NOT_GENESIS_IDENTITY: u32 = 1;
    pub const GENESIS_HASH_MISMATCH: u32 = 2;
    pub const ATTESTATION_UNAVAILABLE: u32 = 3;
    pub const INTERNAL_ERROR: u32 = 4;
}

/// Cached attestation with verification status
#[derive(Debug, Clone)]
pub struct CachedAttestation {
    pub genesis_hash: String,
    pub threshold_signature: BLSSignature,
    pub public_key_set: PublicKeySet,
    pub epoch: u64,
    pub verified_at: Instant,
    pub attested_at: i64,
}

/// Bootstrap attestation protocol implementation
pub struct BootstrapAttestationProtocol {
    config: BootstrapAttestationConfig,
    /// BLS threshold signer for verification
    signer: BLSThresholdSigner,
    /// Cached attestations from bootstrap nodes (by peer_id bytes)
    cached_attestations: Arc<RwLock<HashMap<Vec<u8>, CachedAttestation>>>,
    /// Our own attestation proof (if this node is a genesis identity)
    own_attestation: Arc<RwLock<Option<CachedAttestation>>>,
}

impl BootstrapAttestationProtocol {
    pub fn new(config: BootstrapAttestationConfig) -> Self {
        let threshold_config =
            ThresholdConfig::new(GENESIS_IDENTITY_COUNT, GENESIS_THRESHOLD).expect("Valid config");

        Self {
            config,
            signer: BLSThresholdSigner::new(threshold_config),
            cached_attestations: Arc::new(RwLock::new(HashMap::new())),
            own_attestation: Arc::new(RwLock::new(None)),
        }
    }

    /// Check if attestation verification is required
    pub fn requires_attestation(&self) -> bool {
        self.config.require_attestation
    }

    /// Create the message that gets signed for attestation
    fn create_attestation_message(genesis_hash: &str, epoch: u64) -> Vec<u8> {
        format!("ADIC-GENESIS:{}:{}", genesis_hash, epoch).into_bytes()
    }

    /// Set our own attestation proof (for genesis identity nodes)
    pub async fn set_own_attestation(
        &self,
        genesis_hash: String,
        threshold_signature: BLSSignature,
        public_key_set: PublicKeySet,
        epoch: u64,
        attested_at: i64,
    ) {
        let attestation = CachedAttestation {
            genesis_hash,
            threshold_signature,
            public_key_set,
            epoch,
            verified_at: Instant::now(),
            attested_at,
        };

        let mut own = self.own_attestation.write().await;
        *own = Some(attestation);

        info!("Set own attestation proof for epoch {}", epoch);
    }

    /// Get our own attestation proof as a message
    pub async fn get_own_attestation(&self) -> Option<AttestationMessage> {
        let own = self.own_attestation.read().await;

        own.as_ref().map(|att| {
            let pk_set_bytes =
                bincode::serialize(&att.public_key_set).expect("PK set serialization");

            AttestationMessage::AttestationProof {
                genesis_hash: att.genesis_hash.clone(),
                threshold_signature: att.threshold_signature.as_hex().to_string(),
                public_key_set_hex: hex::encode(pk_set_bytes),
                epoch: att.epoch,
                attested_at: att.attested_at,
            }
        })
    }

    /// Verify an attestation proof
    pub fn verify_attestation(
        &self,
        genesis_hash: &str,
        threshold_signature: &BLSSignature,
        public_key_set: &PublicKeySet,
        epoch: u64,
    ) -> Result<bool, String> {
        // Verify genesis hash matches canonical
        if genesis_hash != CANONICAL_GENESIS_HASH {
            return Err(format!(
                "Genesis hash mismatch: expected {}, got {}",
                CANONICAL_GENESIS_HASH, genesis_hash
            ));
        }

        // Create attestation message
        let message = Self::create_attestation_message(genesis_hash, epoch);

        // Verify threshold signature
        match self.signer.verify(
            public_key_set,
            &message,
            dst::GENESIS_ATTESTATION,
            threshold_signature,
        ) {
            Ok(true) => {
                debug!("Attestation signature verified for epoch {}", epoch);
                Ok(true)
            }
            Ok(false) => Err("Attestation signature verification failed".to_string()),
            Err(e) => Err(format!("BLS verification error: {}", e)),
        }
    }

    /// Process an attestation proof message
    pub async fn process_attestation_proof(
        &self,
        peer_id_bytes: Vec<u8>,
        proof: AttestationMessage,
    ) -> Result<(), String> {
        let (genesis_hash, sig_hex, pk_set_hex, epoch, attested_at) = match proof {
            AttestationMessage::AttestationProof {
                genesis_hash,
                threshold_signature,
                public_key_set_hex,
                epoch,
                attested_at,
            } => (
                genesis_hash,
                threshold_signature,
                public_key_set_hex,
                epoch,
                attested_at,
            ),
            _ => return Err("Expected AttestationProof message".to_string()),
        };

        // Deserialize public key set
        let pk_set_bytes =
            hex::decode(&pk_set_hex).map_err(|e| format!("Invalid public key set hex: {}", e))?;
        let public_key_set: PublicKeySet = bincode::deserialize(&pk_set_bytes)
            .map_err(|e| format!("Failed to deserialize public key set: {}", e))?;

        // Deserialize signature
        let threshold_signature = BLSSignature::from_hex(sig_hex);

        // Verify the attestation
        self.verify_attestation(&genesis_hash, &threshold_signature, &public_key_set, epoch)?;

        // Cache the verified attestation
        let cached = CachedAttestation {
            genesis_hash,
            threshold_signature,
            public_key_set,
            epoch,
            verified_at: Instant::now(),
            attested_at,
        };

        let mut cache = self.cached_attestations.write().await;
        cache.insert(peer_id_bytes.clone(), cached);

        info!(
            peer = hex::encode(&peer_id_bytes[..8.min(peer_id_bytes.len())]),
            epoch = epoch,
            "Cached verified attestation from bootstrap node"
        );

        Ok(())
    }

    /// Check if we have a valid cached attestation for a peer
    pub async fn has_valid_attestation(&self, peer_id_bytes: &[u8]) -> bool {
        let cache = self.cached_attestations.read().await;

        if let Some(att) = cache.get(peer_id_bytes) {
            // Check if attestation is still valid (not expired)
            let age = att.verified_at.elapsed();
            age.as_secs() < self.config.attestation_max_age_secs
        } else {
            false
        }
    }

    /// Get cached attestation for a peer
    pub async fn get_cached_attestation(&self, peer_id_bytes: &[u8]) -> Option<CachedAttestation> {
        let cache = self.cached_attestations.read().await;
        cache.get(peer_id_bytes).cloned()
    }

    /// Remove expired attestations from cache
    pub async fn cleanup_expired_attestations(&self) {
        let mut cache = self.cached_attestations.write().await;
        let max_age = Duration::from_secs(self.config.attestation_max_age_secs);

        let expired: Vec<Vec<u8>> = cache
            .iter()
            .filter(|(_, att)| att.verified_at.elapsed() > max_age)
            .map(|(k, _)| k.clone())
            .collect();

        for key in expired {
            cache.remove(&key);
        }
    }

    /// Create a request attestation message
    pub fn create_request_message(epoch: u64) -> AttestationMessage {
        AttestationMessage::RequestAttestation {
            expected_genesis_hash: CANONICAL_GENESIS_HASH.to_string(),
            epoch,
        }
    }

    /// Handle an attestation request (for genesis identity nodes)
    pub async fn handle_attestation_request(
        &self,
        request: AttestationMessage,
    ) -> AttestationMessage {
        let (expected_hash, _epoch) = match request {
            AttestationMessage::RequestAttestation {
                expected_genesis_hash,
                epoch,
            } => (expected_genesis_hash, epoch),
            _ => {
                return AttestationMessage::AttestationError {
                    code: error_codes::INTERNAL_ERROR,
                    message: "Expected RequestAttestation message".to_string(),
                }
            }
        };

        // Verify expected hash matches canonical
        if expected_hash != CANONICAL_GENESIS_HASH {
            return AttestationMessage::AttestationError {
                code: error_codes::GENESIS_HASH_MISMATCH,
                message: format!(
                    "Genesis hash mismatch: expected {}, got {}",
                    CANONICAL_GENESIS_HASH, expected_hash
                ),
            };
        }

        // Return our attestation if we have one
        match self.get_own_attestation().await {
            Some(proof) => proof,
            None => AttestationMessage::AttestationError {
                code: error_codes::ATTESTATION_UNAVAILABLE,
                message: "This node does not have an attestation proof".to_string(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use adic_crypto::bls::{generate_threshold_keys, BLSSignatureShare};

    use super::*;

    fn create_test_attestation() -> (BLSSignature, PublicKeySet) {
        let (pk_set, secret_shares) =
            generate_threshold_keys(GENESIS_IDENTITY_COUNT, GENESIS_THRESHOLD).unwrap();

        let config = ThresholdConfig::new(GENESIS_IDENTITY_COUNT, GENESIS_THRESHOLD).unwrap();
        let signer = BLSThresholdSigner::new(config);

        let message =
            BootstrapAttestationProtocol::create_attestation_message(CANONICAL_GENESIS_HASH, 0);

        // Sign with threshold number of shares
        let shares: Vec<BLSSignatureShare> = (0..GENESIS_THRESHOLD)
            .map(|i| {
                signer
                    .sign_share(&secret_shares[i], i, &message, dst::GENESIS_ATTESTATION)
                    .unwrap()
            })
            .collect();

        // Aggregate
        let aggregated = signer.aggregate_shares(&pk_set, &shares).unwrap();

        (aggregated, pk_set)
    }

    #[test]
    fn test_verify_valid_attestation() {
        let protocol = BootstrapAttestationProtocol::new(BootstrapAttestationConfig::default());

        let (signature, pk_set) = create_test_attestation();

        let result = protocol.verify_attestation(CANONICAL_GENESIS_HASH, &signature, &pk_set, 0);

        assert!(result.is_ok());
        assert!(result.unwrap());
    }

    #[test]
    fn test_verify_wrong_genesis_hash() {
        let protocol = BootstrapAttestationProtocol::new(BootstrapAttestationConfig::default());

        let (signature, pk_set) = create_test_attestation();

        let result = protocol.verify_attestation("wrong_hash", &signature, &pk_set, 0);

        assert!(result.is_err());
        assert!(result.unwrap_err().contains("mismatch"));
    }

    #[test]
    fn test_verify_wrong_epoch() {
        let protocol = BootstrapAttestationProtocol::new(BootstrapAttestationConfig::default());

        let (signature, pk_set) = create_test_attestation();

        // Signature was created for epoch 0, verify with epoch 1
        let result = protocol.verify_attestation(CANONICAL_GENESIS_HASH, &signature, &pk_set, 1);

        // Should fail because message differs
        assert!(result.is_err() || !result.unwrap());
    }

    #[tokio::test]
    async fn test_process_and_cache_attestation() {
        let protocol = BootstrapAttestationProtocol::new(BootstrapAttestationConfig::default());

        let (signature, pk_set) = create_test_attestation();

        let pk_set_bytes = bincode::serialize(&pk_set).unwrap();

        let proof = AttestationMessage::AttestationProof {
            genesis_hash: CANONICAL_GENESIS_HASH.to_string(),
            threshold_signature: signature.as_hex().to_string(),
            public_key_set_hex: hex::encode(pk_set_bytes),
            epoch: 0,
            attested_at: chrono::Utc::now().timestamp(),
        };

        let peer_id = vec![1, 2, 3, 4];

        let result = protocol
            .process_attestation_proof(peer_id.clone(), proof)
            .await;

        assert!(result.is_ok());
        assert!(protocol.has_valid_attestation(&peer_id).await);
    }

    #[tokio::test]
    async fn test_set_and_get_own_attestation() {
        let protocol = BootstrapAttestationProtocol::new(BootstrapAttestationConfig::default());

        let (signature, pk_set) = create_test_attestation();

        protocol
            .set_own_attestation(
                CANONICAL_GENESIS_HASH.to_string(),
                signature,
                pk_set,
                0,
                chrono::Utc::now().timestamp(),
            )
            .await;

        let own = protocol.get_own_attestation().await;
        assert!(own.is_some());

        match own.unwrap() {
            AttestationMessage::AttestationProof { genesis_hash, .. } => {
                assert_eq!(genesis_hash, CANONICAL_GENESIS_HASH);
            }
            _ => panic!("Expected AttestationProof"),
        }
    }

    #[tokio::test]
    async fn test_handle_attestation_request() {
        let protocol = BootstrapAttestationProtocol::new(BootstrapAttestationConfig::default());

        let (signature, pk_set) = create_test_attestation();

        protocol
            .set_own_attestation(
                CANONICAL_GENESIS_HASH.to_string(),
                signature,
                pk_set,
                0,
                chrono::Utc::now().timestamp(),
            )
            .await;

        let request = BootstrapAttestationProtocol::create_request_message(0);
        let response = protocol.handle_attestation_request(request).await;

        match response {
            AttestationMessage::AttestationProof { genesis_hash, .. } => {
                assert_eq!(genesis_hash, CANONICAL_GENESIS_HASH);
            }
            AttestationMessage::AttestationError { message, .. } => {
                panic!("Unexpected error: {}", message);
            }
            _ => panic!("Expected AttestationProof"),
        }
    }

    #[tokio::test]
    async fn test_handle_request_wrong_hash() {
        let protocol = BootstrapAttestationProtocol::new(BootstrapAttestationConfig::default());

        let request = AttestationMessage::RequestAttestation {
            expected_genesis_hash: "wrong_hash".to_string(),
            epoch: 0,
        };

        let response = protocol.handle_attestation_request(request).await;

        match response {
            AttestationMessage::AttestationError { code, .. } => {
                assert_eq!(code, error_codes::GENESIS_HASH_MISMATCH);
            }
            _ => panic!("Expected AttestationError"),
        }
    }
}
