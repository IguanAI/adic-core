//! Halo2 ZK Verifier Implementation
//!
//! This module provides Halo2 PLONK integration for PoUW proof verification.
//! Halo2 is a SNARK-based proof system that uses the PLONK arithmetization
//! with a polynomial commitment scheme (KZG or IPA).
//!
//! # Proof Structure
//!
//! Halo2 proofs consist of:
//! - PLONK proof data (5KB - 15KB typically)
//! - Instance values (public inputs)
//! - Verification key containing circuit structure
//!
//! # Circuit Design
//!
//! For PoUW verification, we use a custom circuit that:
//! 1. Verifies the hash of task inputs
//! 2. Verifies the execution trace commitment
//! 3. Verifies the output hash matches claimed result
//!
//! # Usage
//!
//! ```ignore
//! use adic_pouw::zk::{Halo2Verifier, ZKVerifier, ZKVerifierConfig};
//!
//! let config = ZKVerifierConfig::default();
//! let verifier = Halo2Verifier::new(config);
//!
//! let result = verifier.verify(&proof_bytes, &public_inputs, &vkey);
//! ```

use std::io::Cursor;

use halo2_proofs::{
    circuit::SimpleFloorPlanner,
    plonk::{verify_proof, VerifyingKey},
    poly::{
        commitment::ParamsProver,
        kzg::{
            commitment::{KZGCommitmentScheme, ParamsKZG},
            multiopen::VerifierSHPLONK,
            strategy::SingleStrategy,
        },
    },
    transcript::{Blake2bRead, Challenge255, TranscriptReadBuffer},
    SerdeFormat,
};
use halo2curves::bn256::{Bn256, Fr, G1Affine};
use rand;
use tracing::{debug, warn};

use super::{VerificationResult, ZKProofSystem, ZKVerifier, ZKVerifierConfig};

/// Halo2-based proof verifier using KZG commitments over BN256
///
/// This verifier supports PLONK proofs generated with the Halo2 proving system.
/// It uses the KZG polynomial commitment scheme for efficient verification.
pub struct Halo2Verifier {
    config: ZKVerifierConfig,
    /// Cached KZG parameters (SRS) - None means load from vkey
    params_cache: Option<ParamsKZG<Bn256>>,
}

impl Halo2Verifier {
    /// Create a new Halo2 verifier with the given configuration
    pub fn new(config: ZKVerifierConfig) -> Self {
        Self {
            config,
            params_cache: None,
        }
    }

    /// Create a verifier with pre-loaded KZG parameters
    ///
    /// This is more efficient when verifying multiple proofs with the same circuit size.
    pub fn with_params(config: ZKVerifierConfig, params: ParamsKZG<Bn256>) -> Self {
        Self {
            config,
            params_cache: Some(params),
        }
    }

    /// Deserialize a Halo2 proof from bytes
    fn deserialize_proof(proof_data: &[u8]) -> Result<Vec<u8>, String> {
        // Halo2 proofs are already in raw byte format
        // We just validate the size here
        if proof_data.len() < 100 {
            return Err("Proof data too short for Halo2".to_string());
        }
        Ok(proof_data.to_vec())
    }

    /// Deserialize verification key and extract parameters
    fn deserialize_vkey(
        vkey_data: &[u8],
    ) -> Result<(VerifyingKey<G1Affine>, ParamsKZG<Bn256>), String> {
        if vkey_data.is_empty() {
            return Err("Empty verification key".to_string());
        }

        // The vkey data contains both the verification key and the required params info
        // Format: [params_k (4 bytes)] [vkey data]
        if vkey_data.len() < 4 {
            return Err("Verification key too short".to_string());
        }

        let params_k = u32::from_le_bytes(
            vkey_data[..4]
                .try_into()
                .map_err(|_| "Invalid params_k bytes")?,
        ) as u32;

        // Generate params for the given k value
        // In production, these would be loaded from a trusted ceremony
        let params = ParamsKZG::<Bn256>::setup(params_k, rand::thread_rng());

        // Deserialize the verification key
        // Note: PSE Halo2 v0.3.0 read() takes only reader and format
        let vkey_bytes = &vkey_data[4..];
        let vkey = VerifyingKey::read::<_, PoUWCircuit>(
            &mut Cursor::new(vkey_bytes),
            SerdeFormat::RawBytes,
        )
        .map_err(|e| format!("Failed to deserialize Halo2 vkey: {:?}", e))?;

        Ok((vkey, params))
    }

    /// Parse public inputs from bytes into field elements
    fn parse_public_inputs(public_inputs: &[u8]) -> Result<Vec<Vec<Fr>>, String> {
        // PoUW public inputs: task_hash (32) + input_hash (32) + output_hash (32) + resource_usage (8)
        if public_inputs.len() < 104 {
            return Err(format!(
                "Public inputs too short: {} bytes, expected at least 104",
                public_inputs.len()
            ));
        }

        // Convert bytes to field elements
        // Each 32-byte hash becomes a field element (truncated to fit in Fr)
        let mut instances = Vec::new();

        // Task hash as field element
        let task_hash_fe = bytes_to_field(&public_inputs[0..32])?;
        instances.push(task_hash_fe);

        // Input hash as field element
        let input_hash_fe = bytes_to_field(&public_inputs[32..64])?;
        instances.push(input_hash_fe);

        // Output hash as field element
        let output_hash_fe = bytes_to_field(&public_inputs[64..96])?;
        instances.push(output_hash_fe);

        // Resource usage as field element
        let resource_usage = u64::from_le_bytes(
            public_inputs[96..104]
                .try_into()
                .map_err(|_| "Invalid resource usage bytes")?,
        );
        instances.push(Fr::from(resource_usage));

        // Halo2 expects instances as Vec<Vec<Fr>> (one inner vec per instance column)
        Ok(vec![instances])
    }
}

/// Convert 32 bytes to a BN256 scalar field element
fn bytes_to_field(bytes: &[u8]) -> Result<Fr, String> {
    if bytes.len() != 32 {
        return Err("Expected 32 bytes for field element".to_string());
    }

    // BN256 Fr is ~254 bits, so we need to reduce the 256-bit input
    // Take the first 31 bytes to ensure we're within the field
    let mut arr = [0u8; 32];
    arr[..31].copy_from_slice(&bytes[..31]);
    arr[31] = bytes[31] & 0x3F; // Mask top 2 bits

    Ok(Fr::from_bytes(&arr).unwrap_or(Fr::zero()))
}

/// Placeholder circuit type for PoUW verification
///
/// This defines the structure of the circuit used for PoUW proofs.
/// The actual circuit implementation would define:
/// - Input/output hash verification
/// - Execution trace commitment verification
/// - Resource usage calculation
#[derive(Clone, Debug)]
pub struct PoUWCircuit;

impl halo2_proofs::plonk::Circuit<Fr> for PoUWCircuit {
    type Config = ();
    type FloorPlanner = SimpleFloorPlanner;

    fn without_witnesses(&self) -> Self {
        Self
    }

    fn configure(_meta: &mut halo2_proofs::plonk::ConstraintSystem<Fr>) -> Self::Config {
        // Circuit configuration would go here
        // For now, this is a placeholder
    }

    fn synthesize(
        &self,
        _config: Self::Config,
        _layouter: impl halo2_proofs::circuit::Layouter<Fr>,
    ) -> Result<(), halo2_proofs::plonk::Error> {
        // Circuit synthesis would go here
        Ok(())
    }
}

impl ZKVerifier for Halo2Verifier {
    fn verify(
        &self,
        proof_data: &[u8],
        public_inputs: &[u8],
        verification_key: &[u8],
    ) -> VerificationResult {
        // Validate proof structure first
        if let Err(e) = self.validate_proof_structure(proof_data) {
            return VerificationResult::Invalid(e);
        }

        // Deserialize the proof
        let proof = match Self::deserialize_proof(proof_data) {
            Ok(p) => p,
            Err(e) => {
                warn!("Halo2 proof deserialization failed: {}", e);
                return VerificationResult::Invalid(e);
            }
        };

        // Deserialize the verification key and get params
        let (vkey, params) = match &self.params_cache {
            Some(cached_params) => {
                // Use cached params, just deserialize vkey
                match Self::deserialize_vkey(verification_key) {
                    Ok((vk, _)) => (vk, cached_params.clone()),
                    Err(e) => {
                        warn!("Halo2 vkey deserialization failed: {}", e);
                        return VerificationResult::Invalid(e);
                    }
                }
            }
            None => {
                // Deserialize both vkey and params
                match Self::deserialize_vkey(verification_key) {
                    Ok(result) => result,
                    Err(e) => {
                        warn!("Halo2 vkey deserialization failed: {}", e);
                        return VerificationResult::Invalid(e);
                    }
                }
            }
        };

        // Parse public inputs into field elements
        let instances = match Self::parse_public_inputs(public_inputs) {
            Ok(i) => i,
            Err(e) => {
                warn!("Halo2 public input parsing failed: {}", e);
                return VerificationResult::Invalid(e);
            }
        };

        // Create transcript for verification
        let mut transcript = Blake2bRead::<_, G1Affine, Challenge255<_>>::init(&proof[..]);

        // Verify the proof
        let strategy = SingleStrategy::new(&params);
        let instance_refs: Vec<&[Fr]> = instances.iter().map(|v| v.as_slice()).collect();

        match verify_proof::<
            KZGCommitmentScheme<Bn256>,
            VerifierSHPLONK<'_, Bn256>,
            Challenge255<G1Affine>,
            Blake2bRead<&[u8], G1Affine, Challenge255<G1Affine>>,
            SingleStrategy<'_, Bn256>,
        >(
            &params.verifier_params(),
            &vkey,
            strategy,
            &[&instance_refs],
            &mut transcript,
        ) {
            Ok(_) => {
                debug!("Halo2 proof verification succeeded");
                VerificationResult::Valid
            }
            Err(e) => {
                debug!("Halo2 proof verification failed: {:?}", e);
                VerificationResult::Invalid(format!("Halo2 verification failed: {:?}", e))
            }
        }
    }

    fn proof_system(&self) -> ZKProofSystem {
        ZKProofSystem::Halo2
    }

    fn max_verification_time_ms(&self) -> u64 {
        self.config.max_verification_time_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_halo2_verifier_creation() {
        let config = ZKVerifierConfig::default();
        let verifier = Halo2Verifier::new(config);
        assert_eq!(verifier.proof_system(), ZKProofSystem::Halo2);
    }

    #[test]
    fn test_halo2_proof_structure_validation() {
        let config = ZKVerifierConfig::default();
        let verifier = Halo2Verifier::new(config);

        // Too small
        let small_proof = vec![0u8; 1000];
        let result = verifier.validate_proof_structure(&small_proof);
        assert!(result.is_err());

        // Valid size range
        let valid_size_proof = vec![0u8; 8_000];
        let result = verifier.validate_proof_structure(&valid_size_proof);
        assert!(result.is_ok());
    }

    #[test]
    fn test_bytes_to_field() {
        let bytes = [0u8; 32];
        let result = bytes_to_field(&bytes);
        assert!(result.is_ok());

        let short_bytes = [0u8; 16];
        let result = bytes_to_field(&short_bytes);
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_public_inputs() {
        // Valid public inputs (104 bytes)
        let mut valid_inputs = vec![0u8; 104];
        valid_inputs[96..104].copy_from_slice(&1000u64.to_le_bytes());

        let result = Halo2Verifier::parse_public_inputs(&valid_inputs);
        assert!(result.is_ok());
        let instances = result.unwrap();
        assert_eq!(instances.len(), 1);
        assert_eq!(instances[0].len(), 4);

        // Too short
        let short_inputs = vec![0u8; 50];
        let result = Halo2Verifier::parse_public_inputs(&short_inputs);
        assert!(result.is_err());
    }

    #[test]
    fn test_halo2_invalid_proof_format() {
        let config = ZKVerifierConfig::default();
        let verifier = Halo2Verifier::new(config);

        // Random bytes that aren't a valid Halo2 proof
        let invalid_proof = vec![0xDE, 0xAD, 0xBE, 0xEF; 8_000];
        let public_inputs = vec![0u8; 104];
        let vkey = b"invalid vkey";

        let result = verifier.verify(&invalid_proof, &public_inputs, vkey);
        assert!(result.is_invalid());
    }
}
