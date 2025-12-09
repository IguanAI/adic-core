//! Genesis Anchoring Data Structures
//!
//! Provides encoding and verification for one-time genesis anchoring to L1.

use sha2::{Digest, Sha256};
use thiserror::Error;

/// Magic bytes for ADIC anchor data
pub const ADIC_MAGIC: &[u8; 4] = b"ADIC";

/// Version byte for anchor format
pub const ANCHOR_VERSION: u8 = 0x01;

/// Type byte: Genesis anchor
pub const ANCHOR_TYPE_GENESIS: u8 = 0x01;

/// Type byte: Checkpoint anchor (future)
pub const ANCHOR_TYPE_CHECKPOINT: u8 = 0x02;

/// Target address for genesis anchor transactions
/// This is a vanity burn address: 0x000...AD1C
pub const GENESIS_ANCHOR_ADDRESS: &str = "0x000000000000000000000000000000000000AD1C";

/// Errors for genesis anchor operations
#[derive(Debug, Error)]
pub enum GenesisAnchorError {
    #[error("Invalid magic bytes: expected ADIC")]
    InvalidMagic,

    #[error("Invalid version: expected {expected}, got {got}")]
    InvalidVersion { expected: u8, got: u8 },

    #[error("Invalid type: expected Genesis (0x01), got {0}")]
    InvalidType(u8),

    #[error("Invalid data length: expected {expected}, got {got}")]
    InvalidLength { expected: usize, got: usize },

    #[error("Genesis hash mismatch: expected {expected}, got {got}")]
    HashMismatch { expected: String, got: String },

    #[error("Decode error: {0}")]
    DecodeError(String),
}

/// Genesis anchor data to be submitted to L1
///
/// This is a compact representation of the ADIC genesis for anchoring.
/// Total size: 62 bytes
///
/// Layout:
/// - Magic: "ADIC" (4 bytes)
/// - Version: 0x01 (1 byte)
/// - Type: 0x01 = Genesis (1 byte)
/// - Chain ID hash: SHA256("adic-dag-v1")[0:8] (8 bytes)
/// - Genesis hash (32 bytes)
/// - Timestamp: Unix timestamp (8 bytes)
/// - Total supply: In base units (8 bytes)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenesisAnchorData {
    /// SHA-256 hash of the genesis manifest
    pub genesis_hash: [u8; 32],
    /// First 8 bytes of SHA-256(chain_id)
    pub chain_id_hash: [u8; 8],
    /// Genesis timestamp as Unix epoch
    pub timestamp: u64,
    /// Total supply in base units (1 ADIC = 10^18 base units)
    pub total_supply: u128,
}

impl GenesisAnchorData {
    /// Expected size of encoded data
    pub const ENCODED_SIZE: usize = 4 + 1 + 1 + 8 + 32 + 8 + 8; // 62 bytes

    /// Create genesis anchor data from components
    pub fn new(
        genesis_hash: [u8; 32],
        chain_id: &str,
        timestamp: u64,
        total_supply_adic: f64,
    ) -> Self {
        // Compute chain ID hash
        let mut hasher = Sha256::new();
        hasher.update(chain_id.as_bytes());
        let hash = hasher.finalize();
        let mut chain_id_hash = [0u8; 8];
        chain_id_hash.copy_from_slice(&hash[0..8]);

        // Convert ADIC to base units (10^18)
        let total_supply = (total_supply_adic * 1_000_000_000_000_000_000.0) as u128;

        Self {
            genesis_hash,
            chain_id_hash,
            timestamp,
            total_supply,
        }
    }

    /// Create from a genesis hash hex string
    pub fn from_hash_hex(
        genesis_hash_hex: &str,
        chain_id: &str,
        timestamp: u64,
        total_supply_adic: f64,
    ) -> Result<Self, GenesisAnchorError> {
        let hash_hex = genesis_hash_hex
            .strip_prefix("0x")
            .unwrap_or(genesis_hash_hex);
        let hash_bytes = hex::decode(hash_hex)
            .map_err(|e| GenesisAnchorError::DecodeError(format!("Invalid hex: {}", e)))?;

        if hash_bytes.len() != 32 {
            return Err(GenesisAnchorError::InvalidLength {
                expected: 32,
                got: hash_bytes.len(),
            });
        }

        let mut genesis_hash = [0u8; 32];
        genesis_hash.copy_from_slice(&hash_bytes);

        Ok(Self::new(
            genesis_hash,
            chain_id,
            timestamp,
            total_supply_adic,
        ))
    }

    /// Encode to calldata bytes for L1 submission
    pub fn to_calldata(&self) -> Vec<u8> {
        let mut data = Vec::with_capacity(Self::ENCODED_SIZE);

        // Magic bytes
        data.extend_from_slice(ADIC_MAGIC);

        // Version
        data.push(ANCHOR_VERSION);

        // Type
        data.push(ANCHOR_TYPE_GENESIS);

        // Chain ID hash (8 bytes)
        data.extend_from_slice(&self.chain_id_hash);

        // Genesis hash (32 bytes)
        data.extend_from_slice(&self.genesis_hash);

        // Timestamp (8 bytes, little-endian)
        data.extend_from_slice(&self.timestamp.to_le_bytes());

        // Total supply (8 bytes, little-endian, truncated to u64)
        // Note: We store the high 64 bits since total supply fits in ~60 bits
        let supply_u64 = (self.total_supply / 1_000_000_000_000) as u64; // Store in units of 10^12
        data.extend_from_slice(&supply_u64.to_le_bytes());

        data
    }

    /// Decode from calldata bytes
    pub fn from_calldata(data: &[u8]) -> Result<Self, GenesisAnchorError> {
        if data.len() < Self::ENCODED_SIZE {
            return Err(GenesisAnchorError::InvalidLength {
                expected: Self::ENCODED_SIZE,
                got: data.len(),
            });
        }

        // Check magic
        if &data[0..4] != ADIC_MAGIC {
            return Err(GenesisAnchorError::InvalidMagic);
        }

        // Check version
        if data[4] != ANCHOR_VERSION {
            return Err(GenesisAnchorError::InvalidVersion {
                expected: ANCHOR_VERSION,
                got: data[4],
            });
        }

        // Check type
        if data[5] != ANCHOR_TYPE_GENESIS {
            return Err(GenesisAnchorError::InvalidType(data[5]));
        }

        // Parse chain ID hash
        let mut chain_id_hash = [0u8; 8];
        chain_id_hash.copy_from_slice(&data[6..14]);

        // Parse genesis hash
        let mut genesis_hash = [0u8; 32];
        genesis_hash.copy_from_slice(&data[14..46]);

        // Parse timestamp
        let timestamp =
            u64::from_le_bytes(data[46..54].try_into().expect("slice is exactly 8 bytes"));

        // Parse total supply
        let supply_u64 =
            u64::from_le_bytes(data[54..62].try_into().expect("slice is exactly 8 bytes"));
        let total_supply = (supply_u64 as u128) * 1_000_000_000_000; // Convert back from 10^12 units

        Ok(Self {
            genesis_hash,
            chain_id_hash,
            timestamp,
            total_supply,
        })
    }

    /// Verify this anchor data against a known genesis hash
    pub fn verify_genesis_hash(&self, expected_hash: &[u8; 32]) -> bool {
        self.genesis_hash == *expected_hash
    }

    /// Verify chain ID matches
    pub fn verify_chain_id(&self, chain_id: &str) -> bool {
        let mut hasher = Sha256::new();
        hasher.update(chain_id.as_bytes());
        let hash = hasher.finalize();
        self.chain_id_hash == hash[0..8]
    }

    /// Get genesis hash as hex string
    pub fn genesis_hash_hex(&self) -> String {
        hex::encode(self.genesis_hash)
    }

    /// Get chain ID hash as hex string
    pub fn chain_id_hash_hex(&self) -> String {
        hex::encode(self.chain_id_hash)
    }

    /// Get total supply in ADIC (floating point)
    pub fn total_supply_adic(&self) -> f64 {
        self.total_supply as f64 / 1_000_000_000_000_000_000.0
    }

    /// Compute hash of the anchor data for signing
    pub fn compute_hash(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(self.to_calldata());
        let hash = hasher.finalize();
        let mut result = [0u8; 32];
        result.copy_from_slice(&hash);
        result
    }
}

/// Canonical ADIC mainnet genesis data
pub mod mainnet {
    use super::*;

    /// Canonical genesis hash for ADIC mainnet
    pub const GENESIS_HASH: &str =
        "e03dffb732c202021e35225771c033b1217b0e6241be360ad88f6d7ac43675f8";

    /// Chain ID for mainnet
    pub const CHAIN_ID: &str = "adic-dag-v1";

    /// Genesis timestamp (2025-01-01T00:00:00Z)
    pub const TIMESTAMP: u64 = 1735689600;

    /// Total supply at genesis (300.4M ADIC)
    pub const TOTAL_SUPPLY_ADIC: f64 = 300_400_000.0;

    /// Create the canonical mainnet genesis anchor data
    pub fn genesis_anchor_data() -> Result<GenesisAnchorData, GenesisAnchorError> {
        GenesisAnchorData::from_hash_hex(GENESIS_HASH, CHAIN_ID, TIMESTAMP, TOTAL_SUPPLY_ADIC)
    }

    /// Get the canonical genesis hash as bytes
    pub fn genesis_hash_bytes() -> [u8; 32] {
        let mut hash = [0u8; 32];
        hash.copy_from_slice(&hex::decode(GENESIS_HASH).expect("valid hex"));
        hash
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_genesis_anchor_encoding_roundtrip() {
        let anchor = GenesisAnchorData::new([0xAB; 32], "adic-dag-v1", 1735689600, 300_400_000.0);

        let calldata = anchor.to_calldata();
        assert_eq!(calldata.len(), GenesisAnchorData::ENCODED_SIZE);

        // Check magic
        assert_eq!(&calldata[0..4], b"ADIC");

        // Decode and verify
        let decoded = GenesisAnchorData::from_calldata(&calldata).unwrap();
        assert_eq!(decoded.genesis_hash, anchor.genesis_hash);
        assert_eq!(decoded.chain_id_hash, anchor.chain_id_hash);
        assert_eq!(decoded.timestamp, anchor.timestamp);
        // Allow some precision loss in total supply
        assert!((decoded.total_supply_adic() - anchor.total_supply_adic()).abs() < 1.0);
    }

    #[test]
    fn test_genesis_anchor_from_hex() {
        let anchor = GenesisAnchorData::from_hash_hex(
            "e03dffb732c202021e35225771c033b1217b0e6241be360ad88f6d7ac43675f8",
            "adic-dag-v1",
            1735689600,
            300_400_000.0,
        )
        .unwrap();

        assert_eq!(
            anchor.genesis_hash_hex(),
            "e03dffb732c202021e35225771c033b1217b0e6241be360ad88f6d7ac43675f8"
        );
    }

    #[test]
    fn test_chain_id_verification() {
        let anchor = GenesisAnchorData::new([0u8; 32], "adic-dag-v1", 0, 0.0);

        assert!(anchor.verify_chain_id("adic-dag-v1"));
        assert!(!anchor.verify_chain_id("adic-testnet"));
    }

    #[test]
    fn test_invalid_magic() {
        let mut data = vec![0u8; GenesisAnchorData::ENCODED_SIZE];
        data[0..4].copy_from_slice(b"XXXX");

        let result = GenesisAnchorData::from_calldata(&data);
        assert!(matches!(result, Err(GenesisAnchorError::InvalidMagic)));
    }

    #[test]
    fn test_invalid_version() {
        let mut data = vec![0u8; GenesisAnchorData::ENCODED_SIZE];
        data[0..4].copy_from_slice(b"ADIC");
        data[4] = 0xFF; // Wrong version

        let result = GenesisAnchorData::from_calldata(&data);
        assert!(matches!(
            result,
            Err(GenesisAnchorError::InvalidVersion { .. })
        ));
    }

    #[test]
    fn test_mainnet_genesis_data() {
        let anchor = mainnet::genesis_anchor_data().unwrap();

        assert!(anchor.verify_chain_id(mainnet::CHAIN_ID));
        assert_eq!(anchor.timestamp, mainnet::TIMESTAMP);
        assert!((anchor.total_supply_adic() - mainnet::TOTAL_SUPPLY_ADIC).abs() < 1.0);
    }

    #[test]
    fn test_calldata_size() {
        let anchor = mainnet::genesis_anchor_data().unwrap();
        let calldata = anchor.to_calldata();

        // Verify size matches plan: 62 bytes
        assert_eq!(calldata.len(), 62);
    }

    #[test]
    fn test_genesis_hash_verification() {
        let anchor = mainnet::genesis_anchor_data().unwrap();
        let expected = mainnet::genesis_hash_bytes();

        assert!(anchor.verify_genesis_hash(&expected));
        assert!(!anchor.verify_genesis_hash(&[0u8; 32]));
    }
}
