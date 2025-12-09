//! ZK Verifier Traits and Types
//!
//! Defines the core abstraction for ZK proof verification that can be
//! implemented by different backends (SP1, Halo2, Risc0, etc.)

use serde::{Deserialize, Serialize};

/// Type of ZK proof system (for cryptographic verification)
/// Note: This is different from `crate::types::ProofType` which is for execution proofs
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ZKProofSystem {
    /// SP1 zkVM proofs (STARK-based)
    SP1,
    /// Halo2 PLONK proofs
    Halo2,
    /// Risc0 zkVM proofs (STARK-based)
    Risc0,
    /// Groth16 SNARKs (requires trusted setup)
    Groth16,
    /// Placeholder for development
    Placeholder,
}

impl ZKProofSystem {
    /// Expected proof size range in bytes
    pub fn expected_size_range(&self) -> (usize, usize) {
        match self {
            ZKProofSystem::SP1 => (100_000, 500_000), // 100KB - 500KB
            ZKProofSystem::Halo2 => (5_000, 15_000),  // 5KB - 15KB
            ZKProofSystem::Risc0 => (200_000, 1_000_000), // 200KB - 1MB
            ZKProofSystem::Groth16 => (192, 256),     // ~200 bytes
            ZKProofSystem::Placeholder => (64, 1_000_000), // Any size
        }
    }

    /// Is this a STARK-based proof system?
    pub fn is_stark(&self) -> bool {
        matches!(self, ZKProofSystem::SP1 | ZKProofSystem::Risc0)
    }

    /// Is this a SNARK-based proof system?
    pub fn is_snark(&self) -> bool {
        matches!(self, ZKProofSystem::Halo2 | ZKProofSystem::Groth16)
    }

    /// Does this proof type require a trusted setup?
    pub fn requires_trusted_setup(&self) -> bool {
        matches!(self, ZKProofSystem::Groth16)
    }
}

/// Result of ZK proof verification
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerificationResult {
    /// Proof is valid
    Valid,
    /// Proof is invalid with reason
    Invalid(String),
    /// Verification error (not proof invalidity)
    Error(String),
}

impl VerificationResult {
    /// Check if verification succeeded
    pub fn is_valid(&self) -> bool {
        matches!(self, VerificationResult::Valid)
    }

    /// Check if proof was definitively invalid
    pub fn is_invalid(&self) -> bool {
        matches!(self, VerificationResult::Invalid(_))
    }

    /// Check if there was an error during verification
    pub fn is_error(&self) -> bool {
        matches!(self, VerificationResult::Error(_))
    }

    /// Convert to Result type
    pub fn to_result(&self) -> Result<bool, String> {
        match self {
            VerificationResult::Valid => Ok(true),
            VerificationResult::Invalid(_) => Ok(false),
            VerificationResult::Error(e) => Err(e.clone()),
        }
    }
}

/// Configuration for ZK verifier
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZKVerifierConfig {
    /// Maximum time allowed for verification in milliseconds
    pub max_verification_time_ms: u64,
    /// Whether to cache verification results
    pub enable_caching: bool,
    /// Maximum cache size (number of proofs)
    pub max_cache_size: usize,
    /// Whether to run verification in parallel when possible
    pub parallel_verification: bool,
}

impl Default for ZKVerifierConfig {
    fn default() -> Self {
        Self {
            max_verification_time_ms: 200, // 200ms timeout per plan
            enable_caching: true,
            max_cache_size: 1000,
            parallel_verification: true,
        }
    }
}

/// Core trait for ZK proof verification
///
/// Implementations should be thread-safe (Send + Sync) for use in
/// concurrent consensus validation.
pub trait ZKVerifier: Send + Sync {
    /// Verify a ZK proof
    ///
    /// # Arguments
    /// * `proof_data` - Serialized ZK proof
    /// * `public_inputs` - Public inputs to the circuit/program
    /// * `verification_key` - Verification key (may be empty for some systems)
    ///
    /// # Returns
    /// * `VerificationResult::Valid` if proof is valid
    /// * `VerificationResult::Invalid(reason)` if proof is definitively invalid
    /// * `VerificationResult::Error(msg)` if verification failed due to error
    fn verify(
        &self,
        proof_data: &[u8],
        public_inputs: &[u8],
        verification_key: &[u8],
    ) -> VerificationResult;

    /// Get the proof system this verifier handles
    fn proof_system(&self) -> ZKProofSystem;

    /// Maximum verification time in milliseconds
    fn max_verification_time_ms(&self) -> u64;

    /// Verify with timeout enforcement
    fn verify_with_timeout(
        &self,
        proof_data: &[u8],
        public_inputs: &[u8],
        verification_key: &[u8],
    ) -> VerificationResult {
        use std::time::Instant;

        let start = Instant::now();
        let result = self.verify(proof_data, public_inputs, verification_key);
        let elapsed_ms = start.elapsed().as_millis() as u64;

        if elapsed_ms > self.max_verification_time_ms() {
            return VerificationResult::Error(format!(
                "Verification took {}ms, exceeds limit of {}ms",
                elapsed_ms,
                self.max_verification_time_ms()
            ));
        }

        result
    }

    /// Check if proof data has valid structure for this proof system
    fn validate_proof_structure(&self, proof_data: &[u8]) -> Result<(), String> {
        let (min_size, max_size) = self.proof_system().expected_size_range();

        if proof_data.len() < min_size {
            return Err(format!(
                "Proof too small: {} bytes, expected at least {} for {:?}",
                proof_data.len(),
                min_size,
                self.proof_system()
            ));
        }

        if proof_data.len() > max_size {
            return Err(format!(
                "Proof too large: {} bytes, expected at most {} for {:?}",
                proof_data.len(),
                max_size,
                self.proof_system()
            ));
        }

        Ok(())
    }
}

/// Batch verification support (optional optimization)
#[allow(dead_code)]
pub trait BatchZKVerifier: ZKVerifier {
    /// Verify multiple proofs in a batch
    ///
    /// Batch verification can be more efficient than individual verification
    /// for some proof systems (e.g., Groth16 with pairing batching).
    fn verify_batch(
        &self,
        proofs: &[(&[u8], &[u8], &[u8])], // (proof, inputs, vk)
    ) -> Vec<VerificationResult>;
}

/// PoUW-specific proof data
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PoUWProof {
    /// The ZK proof data
    pub proof: Vec<u8>,
    /// Public inputs (task_hash, input_hash, output_hash)
    pub public_inputs: PoUWPublicInputs,
    /// Proof system used
    pub proof_system: ZKProofSystem,
}

/// Public inputs for PoUW verification
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PoUWPublicInputs {
    /// Hash of the task specification
    pub task_hash: [u8; 32],
    /// Hash of the input data
    pub input_hash: [u8; 32],
    /// Hash of the output/result
    pub output_hash: [u8; 32],
    /// Execution resource usage (gas-like metric)
    pub resource_usage: u64,
}

impl PoUWPublicInputs {
    /// Serialize public inputs for verification
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(104);
        bytes.extend_from_slice(&self.task_hash);
        bytes.extend_from_slice(&self.input_hash);
        bytes.extend_from_slice(&self.output_hash);
        bytes.extend_from_slice(&self.resource_usage.to_le_bytes());
        bytes
    }

    /// Deserialize public inputs
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 104 {
            return Err(format!("Public inputs too short: {} bytes", bytes.len()));
        }

        let mut task_hash = [0u8; 32];
        let mut input_hash = [0u8; 32];
        let mut output_hash = [0u8; 32];

        task_hash.copy_from_slice(&bytes[0..32]);
        input_hash.copy_from_slice(&bytes[32..64]);
        output_hash.copy_from_slice(&bytes[64..96]);

        let resource_usage = u64::from_le_bytes(
            bytes[96..104]
                .try_into()
                .expect("slice is exactly 8 bytes after length check"),
        );

        Ok(Self {
            task_hash,
            input_hash,
            output_hash,
            resource_usage,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_zk_proof_system_size_ranges() {
        assert!(ZKProofSystem::Groth16.expected_size_range().0 < 500);
        assert!(ZKProofSystem::SP1.expected_size_range().0 > 10_000);
        assert!(ZKProofSystem::Halo2.expected_size_range().1 < 50_000);
    }

    #[test]
    fn test_zk_proof_system_properties() {
        assert!(ZKProofSystem::SP1.is_stark());
        assert!(ZKProofSystem::Risc0.is_stark());
        assert!(ZKProofSystem::Halo2.is_snark());
        assert!(ZKProofSystem::Groth16.is_snark());

        assert!(ZKProofSystem::Groth16.requires_trusted_setup());
        assert!(!ZKProofSystem::Halo2.requires_trusted_setup());
        assert!(!ZKProofSystem::SP1.requires_trusted_setup());
    }

    #[test]
    fn test_verification_result() {
        assert!(VerificationResult::Valid.is_valid());
        assert!(!VerificationResult::Valid.is_invalid());

        assert!(VerificationResult::Invalid("test".to_string()).is_invalid());
        assert!(!VerificationResult::Invalid("test".to_string()).is_valid());

        assert!(VerificationResult::Error("err".to_string()).is_error());

        assert_eq!(VerificationResult::Valid.to_result(), Ok(true));
        assert_eq!(
            VerificationResult::Invalid("bad".to_string()).to_result(),
            Ok(false)
        );
    }

    #[test]
    fn test_pouw_public_inputs_roundtrip() {
        let inputs = PoUWPublicInputs {
            task_hash: [1u8; 32],
            input_hash: [2u8; 32],
            output_hash: [3u8; 32],
            resource_usage: 12345,
        };

        let bytes = inputs.to_bytes();
        let decoded = PoUWPublicInputs::from_bytes(&bytes).unwrap();

        assert_eq!(inputs.task_hash, decoded.task_hash);
        assert_eq!(inputs.input_hash, decoded.input_hash);
        assert_eq!(inputs.output_hash, decoded.output_hash);
        assert_eq!(inputs.resource_usage, decoded.resource_usage);
    }

    #[test]
    fn test_default_config() {
        let config = ZKVerifierConfig::default();
        assert_eq!(config.max_verification_time_ms, 200);
        assert!(config.enable_caching);
    }
}
