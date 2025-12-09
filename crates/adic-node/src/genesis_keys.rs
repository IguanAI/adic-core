//! Genesis Key Management for BLS Threshold Attestation
//!
//! Manages BLS key shares for genesis identities (g0-g3) to sign
//! genesis attestations. Only bootstrap nodes that are genesis identities
//! need to have a secret key share.
//!
//! # Security Model
//!
//! - 4 genesis identities (n=4)
//! - 3-of-4 threshold (k=3) for Byzantine fault tolerance
//! - Tolerates 1 malicious/compromised genesis identity
//!
//! # Key Management
//!
//! Secret key shares are generated during a one-time key ceremony and
//! distributed securely to each genesis identity. The public key set
//! is embedded in the genesis manifest.

use std::path::PathBuf;

use adic_crypto::bls::{
    dst, generate_threshold_keys, BLSError, BLSSignature, BLSSignatureShare, BLSThresholdSigner,
    ThresholdConfig,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use threshold_crypto::{PublicKeySet, SecretKeyShare};
use tracing::{debug, info};

/// Genesis trust parameters
pub const GENESIS_IDENTITY_COUNT: usize = 4; // n = 4 (g0, g1, g2, g3)
pub const GENESIS_THRESHOLD: usize = 3; // k = 3 (3-of-4 threshold)

/// Genesis key manager errors
#[derive(Debug, Error)]
pub enum GenesisKeyError {
    #[error("Not a genesis identity node")]
    NotGenesisIdentity,

    #[error("Invalid genesis identity index: {0}, must be 0-3")]
    InvalidIdentityIndex(usize),

    #[error("Key share not loaded")]
    KeyShareNotLoaded,

    #[error("Public key set not loaded")]
    PublicKeySetNotLoaded,

    #[error("BLS error: {0}")]
    BLSError(#[from] BLSError),

    #[error("IO error: {0}")]
    IoError(#[from] std::io::Error),

    #[error("Serialization error: {0}")]
    SerializationError(String),

    #[error("Invalid public key set hex")]
    InvalidPublicKeySetHex,
}

pub type Result<T> = std::result::Result<T, GenesisKeyError>;

/// Genesis identity information (non-secret)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenesisIdentityInfo {
    /// Identity index (0-3 for g0-g3)
    pub identity_index: usize,
    /// Human-readable identity name
    pub identity_name: String,
    /// Ed25519 public key for this identity (hex)
    pub ed25519_public_key: String,
    /// Epoch when this identity was added
    pub added_epoch: u64,
}

impl GenesisIdentityInfo {
    pub fn new(index: usize, ed25519_pubkey_hex: String) -> Result<Self> {
        if index >= GENESIS_IDENTITY_COUNT {
            return Err(GenesisKeyError::InvalidIdentityIndex(index));
        }

        Ok(Self {
            identity_index: index,
            identity_name: format!("g{}", index),
            ed25519_public_key: ed25519_pubkey_hex,
            added_epoch: 0,
        })
    }
}

/// Genesis key manager for a single node
///
/// If this node is a genesis identity (g0-g3), it will have a secret key share.
/// All nodes can verify attestations using the public key set.
pub struct GenesisKeyManager {
    /// Path to genesis key storage
    data_dir: PathBuf,

    /// This node's genesis identity info (if it's a genesis identity)
    identity: Option<GenesisIdentityInfo>,

    /// BLS secret key share (only for genesis identity nodes)
    secret_key_share: Option<SecretKeyShare>,

    /// BLS public key set (for all nodes to verify attestations)
    public_key_set: Option<PublicKeySet>,

    /// Threshold signer
    signer: BLSThresholdSigner,
}

impl GenesisKeyManager {
    /// Create a new genesis key manager
    pub fn new(data_dir: PathBuf) -> Self {
        let config =
            ThresholdConfig::new(GENESIS_IDENTITY_COUNT, GENESIS_THRESHOLD).expect("Valid config");

        Self {
            data_dir,
            identity: None,
            secret_key_share: None,
            public_key_set: None,
            signer: BLSThresholdSigner::new(config),
        }
    }

    /// Check if this node is a genesis identity
    pub fn is_genesis_identity(&self) -> bool {
        self.identity.is_some() && self.secret_key_share.is_some()
    }

    /// Get the genesis identity index (0-3) if this is a genesis identity
    pub fn identity_index(&self) -> Option<usize> {
        self.identity.as_ref().map(|i| i.identity_index)
    }

    /// Get the public key set for verification
    pub fn public_key_set(&self) -> Option<&PublicKeySet> {
        self.public_key_set.as_ref()
    }

    /// Get the public key set as hex string
    pub fn public_key_set_hex(&self) -> Result<String> {
        let pk_set = self
            .public_key_set
            .as_ref()
            .ok_or(GenesisKeyError::PublicKeySetNotLoaded)?;

        Self::serialize_public_key_set(pk_set)
    }

    /// Load public key set from hex string
    pub fn load_public_key_set_from_hex(&mut self, hex_str: &str) -> Result<()> {
        let pk_set = Self::deserialize_public_key_set(hex_str)?;
        self.public_key_set = Some(pk_set);
        debug!("Loaded public key set from hex");
        Ok(())
    }

    /// Initialize as a genesis identity node with pre-generated keys
    ///
    /// This is called during bootstrap node setup with keys from the key ceremony.
    pub fn initialize_as_genesis_identity(
        &mut self,
        identity_index: usize,
        ed25519_pubkey_hex: String,
        secret_key_share: SecretKeyShare,
        public_key_set: PublicKeySet,
    ) -> Result<()> {
        let identity = GenesisIdentityInfo::new(identity_index, ed25519_pubkey_hex)?;

        self.identity = Some(identity);
        self.secret_key_share = Some(secret_key_share);
        self.public_key_set = Some(public_key_set);

        info!(
            identity_index = identity_index,
            "Initialized as genesis identity g{}", identity_index
        );

        Ok(())
    }

    /// Sign a genesis attestation message
    ///
    /// Only callable by genesis identity nodes.
    pub fn sign_genesis_attestation(&self, message: &[u8]) -> Result<BLSSignatureShare> {
        let identity = self
            .identity
            .as_ref()
            .ok_or(GenesisKeyError::NotGenesisIdentity)?;

        let secret_share = self
            .secret_key_share
            .as_ref()
            .ok_or(GenesisKeyError::KeyShareNotLoaded)?;

        let sig_share = self.signer.sign_share(
            secret_share,
            identity.identity_index,
            message,
            dst::GENESIS_ATTESTATION,
        )?;

        debug!(
            identity = identity.identity_name,
            "Signed genesis attestation"
        );

        Ok(sig_share)
    }

    /// Verify a single genesis attestation signature share
    pub fn verify_attestation_share(
        &self,
        message: &[u8],
        share: &BLSSignatureShare,
    ) -> Result<bool> {
        let pk_set = self
            .public_key_set
            .as_ref()
            .ok_or(GenesisKeyError::PublicKeySetNotLoaded)?;

        self.signer
            .verify_share(pk_set, message, dst::GENESIS_ATTESTATION, share)
            .map_err(GenesisKeyError::from)
    }

    /// Aggregate signature shares into a threshold signature
    pub fn aggregate_attestation_shares(
        &self,
        shares: &[BLSSignatureShare],
    ) -> Result<BLSSignature> {
        let pk_set = self
            .public_key_set
            .as_ref()
            .ok_or(GenesisKeyError::PublicKeySetNotLoaded)?;

        self.signer
            .aggregate_shares(pk_set, shares)
            .map_err(GenesisKeyError::from)
    }

    /// Verify a threshold genesis attestation signature
    pub fn verify_attestation(&self, message: &[u8], signature: &BLSSignature) -> Result<bool> {
        let pk_set = self
            .public_key_set
            .as_ref()
            .ok_or(GenesisKeyError::PublicKeySetNotLoaded)?;

        self.signer
            .verify(pk_set, message, dst::GENESIS_ATTESTATION, signature)
            .map_err(GenesisKeyError::from)
    }

    /// Save identity info to disk (non-secret)
    pub fn save_identity(&self) -> Result<()> {
        let identity = self
            .identity
            .as_ref()
            .ok_or(GenesisKeyError::NotGenesisIdentity)?;

        let genesis_dir = self.data_dir.join("genesis");
        std::fs::create_dir_all(&genesis_dir)?;

        let identity_path = genesis_dir.join("identity.json");
        let json = serde_json::to_string_pretty(identity)
            .map_err(|e| GenesisKeyError::SerializationError(e.to_string()))?;

        std::fs::write(&identity_path, json)?;
        debug!(path = ?identity_path, "Saved genesis identity info");

        Ok(())
    }

    /// Load identity info from disk
    pub fn load_identity(&mut self) -> Result<()> {
        let identity_path = self.data_dir.join("genesis").join("identity.json");

        if !identity_path.exists() {
            return Err(GenesisKeyError::NotGenesisIdentity);
        }

        let json = std::fs::read_to_string(&identity_path)?;
        let identity: GenesisIdentityInfo = serde_json::from_str(&json)
            .map_err(|e| GenesisKeyError::SerializationError(e.to_string()))?;

        self.identity = Some(identity);
        debug!(path = ?identity_path, "Loaded genesis identity info");

        Ok(())
    }

    /// Generate new genesis keys for all 4 identities
    ///
    /// This is a one-time ceremony function. In production, this should be
    /// done in a secure, distributed manner.
    ///
    /// Returns: (public_key_set, Vec<secret_key_share>)
    pub fn generate_genesis_keys() -> Result<(PublicKeySet, Vec<SecretKeyShare>)> {
        info!(
            "Generating genesis keys: {}-of-{} threshold",
            GENESIS_THRESHOLD, GENESIS_IDENTITY_COUNT
        );

        let (pk_set, secret_shares) =
            generate_threshold_keys(GENESIS_IDENTITY_COUNT, GENESIS_THRESHOLD)?;

        info!(
            "Generated {} secret key shares and public key set",
            secret_shares.len()
        );

        Ok((pk_set, secret_shares))
    }

    /// Serialize public key set to hex string (for storage in genesis.json)
    pub fn serialize_public_key_set(pk_set: &PublicKeySet) -> Result<String> {
        let bytes = bincode::serialize(pk_set)
            .map_err(|e| GenesisKeyError::SerializationError(e.to_string()))?;
        Ok(hex::encode(bytes))
    }

    /// Deserialize public key set from hex string
    pub fn deserialize_public_key_set(hex_str: &str) -> Result<PublicKeySet> {
        let bytes =
            hex::decode(hex_str.trim()).map_err(|_| GenesisKeyError::InvalidPublicKeySetHex)?;
        bincode::deserialize(&bytes).map_err(|e| GenesisKeyError::SerializationError(e.to_string()))
    }

    /// Serialize a secret key share to hex string
    ///
    /// WARNING: Handle this with extreme care! Secret key shares must be
    /// protected and distributed securely.
    ///
    /// Uses threshold_crypto's SerdeSecret wrapper for explicit secret serialization.
    pub fn serialize_secret_key_share(share: &SecretKeyShare) -> Result<String> {
        use threshold_crypto::serde_impl::SerdeSecret;
        // SerdeSecret wrapper enables explicit serialization of secret keys
        let bytes = bincode::serialize(&SerdeSecret(share)).map_err(|e| {
            GenesisKeyError::SerializationError(format!(
                "Failed to serialize secret key share: {}",
                e
            ))
        })?;
        Ok(hex::encode(bytes))
    }

    /// Deserialize a secret key share from hex string
    pub fn deserialize_secret_key_share(hex_str: &str) -> Result<SecretKeyShare> {
        let bytes = hex::decode(hex_str.trim())
            .map_err(|e| GenesisKeyError::SerializationError(format!("Invalid hex: {}", e)))?;

        // SecretKeyShare directly implements Deserialize
        bincode::deserialize(&bytes).map_err(|e| {
            GenesisKeyError::SerializationError(format!(
                "Failed to deserialize secret key share: {}",
                e
            ))
        })
    }

    /// Create the attestation message for a genesis hash
    ///
    /// Format: "ADIC-GENESIS:" || genesis_hash || ":" || epoch
    pub fn create_attestation_message(genesis_hash: &str, epoch: u64) -> Vec<u8> {
        format!("ADIC-GENESIS:{}:{}", genesis_hash, epoch).into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn test_genesis_key_generation() {
        let (pk_set, shares) = GenesisKeyManager::generate_genesis_keys().unwrap();

        assert_eq!(shares.len(), GENESIS_IDENTITY_COUNT);

        // Verify public key set can be serialized/deserialized
        let pk_hex = GenesisKeyManager::serialize_public_key_set(&pk_set).unwrap();
        let pk_restored = GenesisKeyManager::deserialize_public_key_set(&pk_hex).unwrap();

        // Verify they produce the same public key
        assert_eq!(
            pk_set.public_key().to_bytes(),
            pk_restored.public_key().to_bytes()
        );
    }

    #[test]
    fn test_sign_and_verify_attestation() {
        let temp_dir = TempDir::new().unwrap();

        // Generate keys
        let (pk_set, secret_shares) = GenesisKeyManager::generate_genesis_keys().unwrap();

        // Create key manager for g0
        let mut manager = GenesisKeyManager::new(temp_dir.path().to_path_buf());
        manager
            .initialize_as_genesis_identity(
                0,
                "test_pubkey".to_string(),
                secret_shares[0].clone(),
                pk_set.clone(),
            )
            .unwrap();

        // Create attestation message
        let genesis_hash = "e03dffb732c202021e35225771c033b1217b0e6241be360ad88f6d7ac43675f8";
        let message = GenesisKeyManager::create_attestation_message(genesis_hash, 0);

        // Sign with g0
        let share0 = manager.sign_genesis_attestation(&message).unwrap();

        // Verify share
        assert!(manager.verify_attestation_share(&message, &share0).unwrap());
    }

    #[test]
    fn test_threshold_aggregation() {
        let temp_dir = TempDir::new().unwrap();

        // Generate keys
        let (pk_set, secret_shares) = GenesisKeyManager::generate_genesis_keys().unwrap();

        // Create attestation message
        let genesis_hash = "e03dffb732c202021e35225771c033b1217b0e6241be360ad88f6d7ac43675f8";
        let message = GenesisKeyManager::create_attestation_message(genesis_hash, 0);

        // Collect 3 signature shares (threshold)
        let config = ThresholdConfig::new(GENESIS_IDENTITY_COUNT, GENESIS_THRESHOLD).unwrap();
        let signer = BLSThresholdSigner::new(config);

        let shares: Vec<BLSSignatureShare> = (0..GENESIS_THRESHOLD)
            .map(|i| {
                signer
                    .sign_share(&secret_shares[i], i, &message, dst::GENESIS_ATTESTATION)
                    .unwrap()
            })
            .collect();

        // Create verifier manager
        let mut verifier = GenesisKeyManager::new(temp_dir.path().to_path_buf());
        verifier.public_key_set = Some(pk_set);

        // Aggregate
        let aggregated = verifier.aggregate_attestation_shares(&shares).unwrap();

        // Verify aggregated signature
        assert!(verifier.verify_attestation(&message, &aggregated).unwrap());
    }

    #[test]
    fn test_insufficient_shares_fails() {
        let temp_dir = TempDir::new().unwrap();

        // Generate keys
        let (pk_set, secret_shares) = GenesisKeyManager::generate_genesis_keys().unwrap();

        let message = b"test message";

        // Only 2 shares (below threshold of 3)
        let config = ThresholdConfig::new(GENESIS_IDENTITY_COUNT, GENESIS_THRESHOLD).unwrap();
        let signer = BLSThresholdSigner::new(config);

        let shares: Vec<BLSSignatureShare> = (0..2)
            .map(|i| {
                signer
                    .sign_share(&secret_shares[i], i, message, dst::GENESIS_ATTESTATION)
                    .unwrap()
            })
            .collect();

        let mut verifier = GenesisKeyManager::new(temp_dir.path().to_path_buf());
        verifier.public_key_set = Some(pk_set);

        // Should fail with insufficient shares
        let result = verifier.aggregate_attestation_shares(&shares);
        assert!(result.is_err());
    }

    #[test]
    fn test_save_and_load_identity() {
        let temp_dir = TempDir::new().unwrap();

        let (pk_set, secret_shares) = GenesisKeyManager::generate_genesis_keys().unwrap();

        // Initialize and save
        let mut manager = GenesisKeyManager::new(temp_dir.path().to_path_buf());
        manager
            .initialize_as_genesis_identity(
                1,
                "ed25519_pubkey_hex".to_string(),
                secret_shares[1].clone(),
                pk_set.clone(),
            )
            .unwrap();

        manager.save_identity().unwrap();

        // Load in new manager (identity only, not key share)
        let mut loaded = GenesisKeyManager::new(temp_dir.path().to_path_buf());
        loaded.load_identity().unwrap();

        assert_eq!(loaded.identity.as_ref().unwrap().identity_index, 1);
        assert_eq!(
            loaded.identity.as_ref().unwrap().identity_name,
            "g1".to_string()
        );
    }

    #[test]
    fn test_wrong_message_fails_verification() {
        let temp_dir = TempDir::new().unwrap();

        let (pk_set, secret_shares) = GenesisKeyManager::generate_genesis_keys().unwrap();

        // Create key manager and sign
        let mut manager = GenesisKeyManager::new(temp_dir.path().to_path_buf());
        manager
            .initialize_as_genesis_identity(
                0,
                "test".to_string(),
                secret_shares[0].clone(),
                pk_set.clone(),
            )
            .unwrap();

        let message = b"original message";
        let share = manager.sign_genesis_attestation(message).unwrap();

        // Verify with different message should fail
        let wrong_message = b"different message";
        assert!(!manager
            .verify_attestation_share(wrong_message, &share)
            .unwrap());
    }

    #[test]
    fn test_public_key_set_hex_roundtrip() {
        let (pk_set, _) = GenesisKeyManager::generate_genesis_keys().unwrap();

        let hex = GenesisKeyManager::serialize_public_key_set(&pk_set).unwrap();
        let restored = GenesisKeyManager::deserialize_public_key_set(&hex).unwrap();

        // Sign with original, verify with restored
        let config = ThresholdConfig::new(GENESIS_IDENTITY_COUNT, GENESIS_THRESHOLD).unwrap();
        let _signer = BLSThresholdSigner::new(config);

        // The public keys should match
        assert_eq!(
            pk_set.public_key().to_bytes(),
            restored.public_key().to_bytes()
        );
    }
}
