//! L1 Anchoring Interface
//!
//! Provides abstraction layer for anchoring ADIC finality proofs to L1 blockchains.
//!
//! # Design
//!
//! Per ADIC-DAG paper §8: Optional L1 anchoring provides additional finality guarantees
//! by posting succinct proofs to external chains (ETH, BTC).
//!
//! ## Proof Structure
//!
//! An L1 anchor proof contains:
//! - Checkpoint hash (merkle root of finalized messages)
//! - Epoch number
//! - Finality witness (F1 k-core or F2 homology parameters)
//! - BLS threshold signature from committee
//!
//! ## Chain Support
//!
//! - **Ethereum**: Calldata or blob submission, contract verification
//! - **Bitcoin**: OP_RETURN data, SPV proofs
//! - **Future**: Support for other L1s via trait implementation
//!
//! # Genesis Anchoring
//!
//! One-time anchoring of ADIC genesis to establish immutable reference:
//!
//! ```rust,ignore
//! use adic_finality::l1_anchor::{GenesisAnchorData, mainnet};
//!
//! // Get canonical mainnet genesis anchor data
//! let anchor_data = mainnet::genesis_anchor_data()?;
//!
//! // Encode for submission
//! let calldata = anchor_data.to_calldata();
//! ```
//!
//! # Ongoing Anchoring (Future)
//!
//! ```rust,ignore
//! use adic_finality::l1_anchor::{L1Anchor, AnchorProof, MockL1Anchor};
//!
//! // Create mock anchor for testing
//! let anchor = MockL1Anchor::new();
//!
//! // Submit checkpoint
//! let proof = AnchorProof {
//!     checkpoint_hash: [0u8; 32],
//!     epoch: 100,
//!     finality_witness: FinalityWitness::F1 { k: 3, depth: 12, diversity: 5 },
//!     signature: threshold_sig,
//!     num_signers: 3,
//!     threshold: 2,
//! };
//!
//! let tx_id = anchor.submit_proof(&proof).await?;
//! ```

pub mod genesis_anchor;

#[cfg(feature = "ethereum-anchor")]
pub mod ethereum;

// Re-exports
use std::fmt;

use async_trait::async_trait;
#[cfg(feature = "ethereum-anchor")]
pub use ethereum::{EthereumAnchor, EthereumConfig, GenesisAnchorResult};
pub use genesis_anchor::{
    mainnet, GenesisAnchorData, GenesisAnchorError, ADIC_MAGIC, ANCHOR_TYPE_CHECKPOINT,
    ANCHOR_TYPE_GENESIS, ANCHOR_VERSION, GENESIS_ANCHOR_ADDRESS,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Helper to encode bytes as hex string
fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// L1 chain identifiers
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum L1Chain {
    /// Ethereum mainnet
    Ethereum,
    /// Ethereum Sepolia testnet
    EthereumSepolia,
    /// Bitcoin mainnet
    Bitcoin,
    /// Bitcoin testnet
    BitcoinTestnet,
    /// Local mock chain (testing only)
    Mock,
}

impl fmt::Display for L1Chain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            L1Chain::Ethereum => write!(f, "ethereum"),
            L1Chain::EthereumSepolia => write!(f, "ethereum-sepolia"),
            L1Chain::Bitcoin => write!(f, "bitcoin"),
            L1Chain::BitcoinTestnet => write!(f, "bitcoin-testnet"),
            L1Chain::Mock => write!(f, "mock"),
        }
    }
}

/// Finality witness data included in anchor proof
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FinalityWitness {
    /// F1 (k-core) finality witness
    F1 {
        /// k-core value achieved
        k: usize,
        /// Depth of finalized message
        depth: u32,
        /// Diversity score
        diversity: usize,
    },
    /// F2 (persistent homology) finality witness
    F2 {
        /// H_d stability flag
        h_d_stable: bool,
        /// H_{d-1} bottleneck distance
        bottleneck_distance: f64,
        /// Confidence score (0.0 to 1.0)
        confidence: f64,
    },
    /// Composite F1 ∧ F2 finality witness (required for governance)
    Composite {
        /// F1 witness data
        f1_k: usize,
        f1_depth: u32,
        /// F2 witness data
        f2_bottleneck: f64,
        f2_confidence: f64,
    },
}

impl FinalityWitness {
    /// Encode witness to bytes for on-chain submission
    pub fn to_bytes(&self) -> Vec<u8> {
        // Simple encoding: type byte + data
        let mut bytes = Vec::new();
        match self {
            FinalityWitness::F1 {
                k,
                depth,
                diversity,
            } => {
                bytes.push(0x01); // F1 type
                bytes.extend_from_slice(&(*k as u32).to_le_bytes());
                bytes.extend_from_slice(&depth.to_le_bytes());
                bytes.extend_from_slice(&(*diversity as u32).to_le_bytes());
            }
            FinalityWitness::F2 {
                h_d_stable,
                bottleneck_distance,
                confidence,
            } => {
                bytes.push(0x02); // F2 type
                bytes.push(if *h_d_stable { 1 } else { 0 });
                bytes.extend_from_slice(&bottleneck_distance.to_le_bytes());
                bytes.extend_from_slice(&confidence.to_le_bytes());
            }
            FinalityWitness::Composite {
                f1_k,
                f1_depth,
                f2_bottleneck,
                f2_confidence,
            } => {
                bytes.push(0x03); // Composite type
                bytes.extend_from_slice(&(*f1_k as u32).to_le_bytes());
                bytes.extend_from_slice(&f1_depth.to_le_bytes());
                bytes.extend_from_slice(&f2_bottleneck.to_le_bytes());
                bytes.extend_from_slice(&f2_confidence.to_le_bytes());
            }
        }
        bytes
    }

    /// Size in bytes when encoded
    pub fn encoded_size(&self) -> usize {
        match self {
            FinalityWitness::F1 { .. } => 1 + 4 + 4 + 4, // type + k + depth + diversity
            FinalityWitness::F2 { .. } => 1 + 1 + 8 + 8, // type + stable + bottleneck + confidence
            FinalityWitness::Composite { .. } => 1 + 4 + 4 + 8 + 8, // type + k + depth + bottleneck + confidence
        }
    }
}

/// Anchor proof submitted to L1
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnchorProof {
    /// Checkpoint merkle root (32 bytes)
    pub checkpoint_hash: [u8; 32],
    /// ADIC epoch number
    pub epoch: u64,
    /// Finality witness data
    pub finality_witness: FinalityWitness,
    /// BLS threshold signature (from committee)
    pub signature: Vec<u8>,
    /// Number of signers (for verification)
    pub num_signers: usize,
    /// Threshold required (for verification)
    pub threshold: usize,
}

impl AnchorProof {
    /// Encode proof for on-chain submission
    pub fn to_calldata(&self) -> Vec<u8> {
        let mut data = Vec::new();

        // Magic bytes for identification
        data.extend_from_slice(b"ADIC"); // 4 bytes

        // Checkpoint hash
        data.extend_from_slice(&self.checkpoint_hash); // 32 bytes

        // Epoch (8 bytes)
        data.extend_from_slice(&self.epoch.to_le_bytes());

        // Witness
        let witness_bytes = self.finality_witness.to_bytes();
        data.extend_from_slice(&(witness_bytes.len() as u16).to_le_bytes()); // 2 bytes length
        data.extend_from_slice(&witness_bytes);

        // Signature
        data.extend_from_slice(&(self.signature.len() as u16).to_le_bytes()); // 2 bytes length
        data.extend_from_slice(&self.signature);

        // Signer info
        data.push(self.num_signers as u8);
        data.push(self.threshold as u8);

        data
    }

    /// Estimate gas cost for Ethereum submission
    pub fn estimate_eth_gas(&self) -> u64 {
        let calldata = self.to_calldata();

        // Base transaction cost
        let base_cost: u64 = 21_000;

        // Calldata cost: 16 gas per non-zero byte, 4 per zero byte
        let calldata_cost: u64 = calldata
            .iter()
            .map(|&b| if b == 0 { 4u64 } else { 16u64 })
            .sum();

        // Contract execution overhead (estimated)
        let execution_cost: u64 = 50_000;

        base_cost + calldata_cost + execution_cost
    }

    /// Estimate vbytes for Bitcoin OP_RETURN
    pub fn estimate_btc_vbytes(&self) -> u64 {
        let calldata = self.to_calldata();

        // OP_RETURN output size
        // 8 (value) + 1 (script length) + 1 (OP_RETURN) + 1 (push length) + data
        let op_return_size = 8 + 1 + 1 + 1 + calldata.len();

        // Typical transaction overhead
        let tx_overhead = 10 + 41 + 32; // version + input + output header

        (tx_overhead + op_return_size) as u64
    }
}

/// Transaction result from L1 submission
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnchorTxResult {
    /// L1 transaction hash/ID
    pub tx_id: String,
    /// L1 chain
    pub chain: L1Chain,
    /// Block number (if confirmed)
    pub block_number: Option<u64>,
    /// Gas/fee used
    pub fee_used: Option<u64>,
    /// Confirmation status
    pub status: AnchorTxStatus,
}

/// Status of anchor transaction
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AnchorTxStatus {
    /// Transaction submitted, waiting for inclusion
    Pending,
    /// Transaction included in block, waiting for confirmations
    Included,
    /// Transaction confirmed (sufficient confirmations)
    Confirmed,
    /// Transaction failed
    Failed,
}

/// L1 anchor error types
#[derive(Debug, Error)]
pub enum L1AnchorError {
    #[error("Chain not supported: {0}")]
    UnsupportedChain(String),

    #[error("Connection failed: {0}")]
    ConnectionFailed(String),

    #[error("Transaction submission failed: {0}")]
    SubmissionFailed(String),

    #[error("Proof verification failed: {0}")]
    VerificationFailed(String),

    #[error("Insufficient funds: required {required}, available {available}")]
    InsufficientFunds { required: String, available: String },

    #[error("Transaction not found: {0}")]
    TxNotFound(String),

    #[error("Timeout waiting for confirmation")]
    Timeout,

    #[error("Configuration error: {0}")]
    ConfigError(String),
}

/// Result type for L1 anchor operations
pub type L1Result<T> = Result<T, L1AnchorError>;

/// Configuration for L1 anchor
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct L1AnchorConfig {
    /// Target L1 chain
    pub chain: L1Chain,
    /// RPC endpoint URL
    pub rpc_url: String,
    /// Contract address (for Ethereum)
    pub contract_address: Option<String>,
    /// Required confirmations before considering anchor final
    pub required_confirmations: u32,
    /// Maximum gas price (for Ethereum, in gwei)
    pub max_gas_price_gwei: Option<u64>,
    /// Submission timeout in seconds
    pub timeout_seconds: u64,
}

impl Default for L1AnchorConfig {
    fn default() -> Self {
        Self {
            chain: L1Chain::Mock,
            rpc_url: String::new(),
            contract_address: None,
            required_confirmations: 6,
            max_gas_price_gwei: Some(100),
            timeout_seconds: 300,
        }
    }
}

/// Core trait for L1 anchoring implementations
#[async_trait]
pub trait L1Anchor: Send + Sync {
    /// Get the target L1 chain
    fn chain(&self) -> L1Chain;

    /// Check if the anchor is connected and ready
    async fn is_connected(&self) -> bool;

    /// Submit an anchor proof to L1
    async fn submit_proof(&self, proof: &AnchorProof) -> L1Result<AnchorTxResult>;

    /// Check status of a previously submitted transaction
    async fn check_tx_status(&self, tx_id: &str) -> L1Result<AnchorTxResult>;

    /// Verify an anchor proof exists on L1
    async fn verify_anchor(&self, checkpoint_hash: &[u8; 32], epoch: u64) -> L1Result<bool>;

    /// Get current gas/fee estimate
    async fn estimate_fee(&self, proof: &AnchorProof) -> L1Result<u64>;

    /// Get current block number
    async fn current_block(&self) -> L1Result<u64>;
}

/// Mock L1 anchor for testing
#[derive(Debug, Default)]
pub struct MockL1Anchor {
    /// Submitted proofs (for verification)
    submitted: std::sync::RwLock<Vec<(AnchorProof, String)>>,
    /// Current block number
    block_number: std::sync::atomic::AtomicU64,
    /// Whether to simulate failures
    simulate_failures: std::sync::atomic::AtomicBool,
}

impl MockL1Anchor {
    /// Create a new mock anchor
    pub fn new() -> Self {
        Self::default()
    }

    /// Set whether to simulate failures
    pub fn set_simulate_failures(&self, simulate: bool) {
        self.simulate_failures
            .store(simulate, std::sync::atomic::Ordering::SeqCst);
    }

    /// Advance block number
    pub fn advance_blocks(&self, count: u64) {
        self.block_number
            .fetch_add(count, std::sync::atomic::Ordering::SeqCst);
    }

    /// Get all submitted proofs
    pub fn get_submitted_proofs(&self) -> Vec<(AnchorProof, String)> {
        self.submitted
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

#[async_trait]
impl L1Anchor for MockL1Anchor {
    fn chain(&self) -> L1Chain {
        L1Chain::Mock
    }

    async fn is_connected(&self) -> bool {
        !self
            .simulate_failures
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    async fn submit_proof(&self, proof: &AnchorProof) -> L1Result<AnchorTxResult> {
        if self
            .simulate_failures
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(L1AnchorError::SubmissionFailed(
                "Simulated failure".to_string(),
            ));
        }

        // Generate mock tx ID using SHA-256
        let mut hasher = Sha256::new();
        hasher.update(proof.checkpoint_hash);
        let hash = hasher.finalize();
        let tx_id = format!("0x{}", to_hex(&hash));

        // Store proof
        self.submitted
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((proof.clone(), tx_id.clone()));

        // Advance block
        let block = self
            .block_number
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        Ok(AnchorTxResult {
            tx_id,
            chain: L1Chain::Mock,
            block_number: Some(block + 1),
            fee_used: Some(21_000),
            status: AnchorTxStatus::Confirmed,
        })
    }

    async fn check_tx_status(&self, tx_id: &str) -> L1Result<AnchorTxResult> {
        let submitted = self
            .submitted
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for (_proof, id) in submitted.iter() {
            if id == tx_id {
                return Ok(AnchorTxResult {
                    tx_id: tx_id.to_string(),
                    chain: L1Chain::Mock,
                    block_number: Some(self.block_number.load(std::sync::atomic::Ordering::SeqCst)),
                    fee_used: Some(21_000),
                    status: AnchorTxStatus::Confirmed,
                });
            }
        }
        Err(L1AnchorError::TxNotFound(tx_id.to_string()))
    }

    async fn verify_anchor(&self, checkpoint_hash: &[u8; 32], epoch: u64) -> L1Result<bool> {
        let submitted = self
            .submitted
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for (proof, _) in submitted.iter() {
            if proof.checkpoint_hash == *checkpoint_hash && proof.epoch == epoch {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn estimate_fee(&self, proof: &AnchorProof) -> L1Result<u64> {
        // Return mock gas estimate
        Ok(proof.estimate_eth_gas())
    }

    async fn current_block(&self) -> L1Result<u64> {
        Ok(self.block_number.load(std::sync::atomic::Ordering::SeqCst))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_finality_witness_encoding() {
        let f1 = FinalityWitness::F1 {
            k: 3,
            depth: 12,
            diversity: 5,
        };
        let bytes = f1.to_bytes();
        assert_eq!(bytes[0], 0x01);
        assert_eq!(f1.encoded_size(), bytes.len());

        let f2 = FinalityWitness::F2 {
            h_d_stable: true,
            bottleneck_distance: 0.05,
            confidence: 0.95,
        };
        let bytes = f2.to_bytes();
        assert_eq!(bytes[0], 0x02);
        assert_eq!(f2.encoded_size(), bytes.len());

        let composite = FinalityWitness::Composite {
            f1_k: 3,
            f1_depth: 12,
            f2_bottleneck: 0.05,
            f2_confidence: 0.95,
        };
        let bytes = composite.to_bytes();
        assert_eq!(bytes[0], 0x03);
        assert_eq!(composite.encoded_size(), bytes.len());
    }

    #[test]
    fn test_anchor_proof_calldata() {
        let proof = AnchorProof {
            checkpoint_hash: [1u8; 32],
            epoch: 100,
            finality_witness: FinalityWitness::F1 {
                k: 3,
                depth: 12,
                diversity: 5,
            },
            signature: vec![0u8; 48],
            num_signers: 3,
            threshold: 2,
        };

        let calldata = proof.to_calldata();

        // Check magic bytes
        assert_eq!(&calldata[0..4], b"ADIC");

        // Check checkpoint hash
        assert_eq!(&calldata[4..36], &[1u8; 32]);

        // Check epoch
        let epoch_bytes = &calldata[36..44];
        let epoch = u64::from_le_bytes(epoch_bytes.try_into().unwrap());
        assert_eq!(epoch, 100);
    }

    #[test]
    fn test_gas_estimation() {
        let proof = AnchorProof {
            checkpoint_hash: [1u8; 32],
            epoch: 100,
            finality_witness: FinalityWitness::F1 {
                k: 3,
                depth: 12,
                diversity: 5,
            },
            signature: vec![0u8; 48],
            num_signers: 3,
            threshold: 2,
        };

        let gas = proof.estimate_eth_gas();
        assert!(gas > 21_000); // Should be more than base cost
        assert!(gas < 200_000); // Should be reasonable

        let vbytes = proof.estimate_btc_vbytes();
        assert!(vbytes > 80); // Should include OP_RETURN
        assert!(vbytes < 500); // Should be reasonable
    }

    #[tokio::test]
    async fn test_mock_anchor_submit() {
        let anchor = MockL1Anchor::new();

        let proof = AnchorProof {
            checkpoint_hash: [2u8; 32],
            epoch: 50,
            finality_witness: FinalityWitness::F2 {
                h_d_stable: true,
                bottleneck_distance: 0.05,
                confidence: 0.9,
            },
            signature: vec![1u8; 48],
            num_signers: 4,
            threshold: 3,
        };

        let result = anchor.submit_proof(&proof).await.unwrap();
        assert_eq!(result.chain, L1Chain::Mock);
        assert_eq!(result.status, AnchorTxStatus::Confirmed);
        assert!(result.block_number.is_some());

        // Verify anchor exists
        let verified = anchor
            .verify_anchor(&proof.checkpoint_hash, 50)
            .await
            .unwrap();
        assert!(verified);

        // Check tx status
        let status = anchor.check_tx_status(&result.tx_id).await.unwrap();
        assert_eq!(status.status, AnchorTxStatus::Confirmed);
    }

    #[tokio::test]
    async fn test_mock_anchor_failure_simulation() {
        let anchor = MockL1Anchor::new();
        anchor.set_simulate_failures(true);

        let proof = AnchorProof {
            checkpoint_hash: [3u8; 32],
            epoch: 60,
            finality_witness: FinalityWitness::F1 {
                k: 3,
                depth: 12,
                diversity: 5,
            },
            signature: vec![0u8; 48],
            num_signers: 3,
            threshold: 2,
        };

        let result = anchor.submit_proof(&proof).await;
        assert!(result.is_err());

        assert!(!anchor.is_connected().await);
    }

    #[tokio::test]
    async fn test_mock_anchor_block_advancement() {
        let anchor = MockL1Anchor::new();

        let block1 = anchor.current_block().await.unwrap();
        anchor.advance_blocks(10);
        let block2 = anchor.current_block().await.unwrap();

        assert_eq!(block2, block1 + 10);
    }

    #[test]
    fn test_l1_chain_display() {
        assert_eq!(format!("{}", L1Chain::Ethereum), "ethereum");
        assert_eq!(format!("{}", L1Chain::Bitcoin), "bitcoin");
        assert_eq!(format!("{}", L1Chain::Mock), "mock");
    }

    #[test]
    fn test_default_config() {
        let config = L1AnchorConfig::default();
        assert_eq!(config.chain, L1Chain::Mock);
        assert_eq!(config.required_confirmations, 6);
    }
}
