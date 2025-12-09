//! ZK Proof Verification Module
//!
//! Provides abstraction layer for different ZK proof backends:
//! - SP1 (primary): zkVM for rapid development
//! - Halo2 (optional): Custom circuits for optimization
//! - Risc0 (alternative): Another zkVM option
//!
//! See docs/ZK_BACKEND_COMPARISON.md for detailed comparison.

mod traits;

pub use traits::{
    PoUWProof, PoUWPublicInputs, VerificationResult, ZKProofSystem, ZKVerifier, ZKVerifierConfig,
};

#[cfg(feature = "zk-sp1")]
mod sp1;
#[cfg(feature = "zk-sp1")]
pub use sp1::SP1Verifier;

#[cfg(feature = "zk-halo2")]
mod halo2;
#[cfg(feature = "zk-halo2")]
pub use halo2::Halo2Verifier;

/// Create a ZK verifier based on available features
pub fn create_verifier(config: ZKVerifierConfig) -> Box<dyn ZKVerifier> {
    #[cfg(feature = "zk-sp1")]
    {
        return Box::new(SP1Verifier::new(config));
    }

    #[cfg(feature = "zk-halo2")]
    {
        return Box::new(Halo2Verifier::new(config));
    }

    #[cfg(not(any(feature = "zk-sp1", feature = "zk-halo2")))]
    {
        // Return placeholder verifier when no ZK backend is enabled
        Box::new(PlaceholderVerifier::new(config))
    }
}

/// Placeholder verifier for development/testing
#[cfg(not(any(feature = "zk-sp1", feature = "zk-halo2")))]
pub struct PlaceholderVerifier {
    config: ZKVerifierConfig,
}

#[cfg(not(any(feature = "zk-sp1", feature = "zk-halo2")))]
impl PlaceholderVerifier {
    pub fn new(config: ZKVerifierConfig) -> Self {
        Self { config }
    }
}

#[cfg(not(any(feature = "zk-sp1", feature = "zk-halo2")))]
impl ZKVerifier for PlaceholderVerifier {
    fn verify(
        &self,
        proof_data: &[u8],
        public_inputs: &[u8],
        _verification_key: &[u8],
    ) -> VerificationResult {
        use tracing::warn;

        warn!("Using placeholder ZK verifier - enable zk-sp1 or zk-halo2 feature for production");

        // Basic sanity checks
        if proof_data.is_empty() {
            return VerificationResult::Invalid("Empty proof data".to_string());
        }

        if proof_data.len() < 64 {
            return VerificationResult::Invalid("Proof data too small".to_string());
        }

        if public_inputs.is_empty() {
            return VerificationResult::Invalid("Empty public inputs".to_string());
        }

        // Accept well-formed proofs in placeholder mode
        VerificationResult::Valid
    }

    fn proof_system(&self) -> ZKProofSystem {
        ZKProofSystem::Placeholder
    }

    fn max_verification_time_ms(&self) -> u64 {
        self.config.max_verification_time_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_create_verifier() {
        let config = ZKVerifierConfig::default();
        let verifier = create_verifier(config);

        // Should return placeholder when no ZK features enabled
        assert_eq!(verifier.proof_system(), ZKProofSystem::Placeholder);
    }

    #[test]
    fn test_placeholder_verifier_basic() {
        let config = ZKVerifierConfig::default();
        let verifier = create_verifier(config);

        // Empty proof should fail
        let result = verifier.verify(&[], b"inputs", b"vk");
        assert!(matches!(result, VerificationResult::Invalid(_)));

        // Too small proof should fail
        let result = verifier.verify(&[0u8; 32], b"inputs", b"vk");
        assert!(matches!(result, VerificationResult::Invalid(_)));

        // Valid-sized proof should pass
        let result = verifier.verify(&[0u8; 128], b"inputs", b"vk");
        assert!(matches!(result, VerificationResult::Valid));
    }

    #[test]
    fn test_placeholder_empty_inputs() {
        let config = ZKVerifierConfig::default();
        let verifier = create_verifier(config);

        // Empty inputs should fail
        let result = verifier.verify(&[0u8; 128], &[], b"vk");
        assert!(matches!(result, VerificationResult::Invalid(_)));
    }
}
