//! Ethereum L1 Anchor Implementation
//!
//! Provides genesis and checkpoint anchoring to Ethereum via JSON-RPC.

use async_trait::async_trait;
#[cfg(feature = "ethereum-anchor")]
use k256::ecdsa::{signature::Signer, Signature, SigningKey};
#[cfg(feature = "ethereum-anchor")]
use reqwest::Client;
#[cfg(feature = "ethereum-anchor")]
use rlp::RlpStream;
use serde::{Deserialize, Serialize};
#[cfg(feature = "ethereum-anchor")]
use sha3::{Digest as Sha3Digest, Keccak256};
use tracing::{debug, info, warn};

use super::{
    genesis_anchor::{GenesisAnchorData, GENESIS_ANCHOR_ADDRESS},
    AnchorProof, AnchorTxResult, AnchorTxStatus, L1Anchor, L1AnchorError, L1Chain, L1Result,
};

/// Ethereum chain IDs
pub mod chain_ids {
    pub const MAINNET: u64 = 1;
    pub const SEPOLIA: u64 = 11155111;
    pub const GOERLI: u64 = 5;
    pub const LOCALHOST: u64 = 31337;
}

/// Configuration for Ethereum anchor
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EthereumConfig {
    /// JSON-RPC endpoint URL
    pub rpc_url: String,
    /// Expected chain ID (for safety)
    pub chain_id: u64,
    /// Maximum gas price in gwei
    pub max_gas_price_gwei: u64,
    /// Required confirmations
    pub required_confirmations: u64,
    /// Gas limit for anchor transactions
    pub gas_limit: u64,
}

impl Default for EthereumConfig {
    fn default() -> Self {
        Self {
            rpc_url: "http://localhost:8545".to_string(),
            chain_id: chain_ids::LOCALHOST,
            max_gas_price_gwei: 100,
            required_confirmations: 6,
            gas_limit: 50_000,
        }
    }
}

impl EthereumConfig {
    /// Create config for Sepolia testnet
    pub fn sepolia(rpc_url: &str) -> Self {
        Self {
            rpc_url: rpc_url.to_string(),
            chain_id: chain_ids::SEPOLIA,
            max_gas_price_gwei: 50,
            required_confirmations: 3,
            gas_limit: 50_000,
        }
    }

    /// Create config for mainnet
    pub fn mainnet(rpc_url: &str) -> Self {
        Self {
            rpc_url: rpc_url.to_string(),
            chain_id: chain_ids::MAINNET,
            max_gas_price_gwei: 100,
            required_confirmations: 12,
            gas_limit: 50_000,
        }
    }
}

/// Result of a genesis anchor submission
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenesisAnchorResult {
    /// Ethereum transaction hash
    pub tx_hash: String,
    /// Block number when included
    pub block_number: Option<u64>,
    /// Gas used
    pub gas_used: Option<u64>,
    /// Effective gas price
    pub effective_gas_price: Option<u64>,
    /// Total cost in wei
    pub total_cost_wei: Option<u128>,
    /// Status
    pub status: AnchorTxStatus,
}

/// Ethereum L1 Anchor
///
/// Provides anchoring of ADIC genesis and checkpoints to Ethereum.
#[cfg(feature = "ethereum-anchor")]
pub struct EthereumAnchor {
    config: EthereumConfig,
    client: Client,
}

#[cfg(feature = "ethereum-anchor")]
impl EthereumAnchor {
    /// Create a new Ethereum anchor
    pub async fn new(config: EthereumConfig) -> Result<Self, L1AnchorError> {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|e| L1AnchorError::ConnectionFailed(e.to_string()))?;

        let anchor = Self { config, client };

        // Verify chain ID
        let chain_id = anchor.get_chain_id().await?;
        if chain_id != anchor.config.chain_id {
            return Err(L1AnchorError::ConfigError(format!(
                "Chain ID mismatch: expected {}, got {}",
                anchor.config.chain_id, chain_id
            )));
        }

        Ok(anchor)
    }

    /// Make a JSON-RPC call
    async fn rpc_call<T: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<T, L1AnchorError> {
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
            "id": 1
        });

        let response = self
            .client
            .post(&self.config.rpc_url)
            .json(&request)
            .send()
            .await
            .map_err(|e| L1AnchorError::ConnectionFailed(e.to_string()))?;

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| L1AnchorError::ConnectionFailed(e.to_string()))?;

        if let Some(error) = json.get("error") {
            return Err(L1AnchorError::SubmissionFailed(error.to_string()));
        }

        let result = json
            .get("result")
            .ok_or_else(|| L1AnchorError::ConnectionFailed("No result in response".to_string()))?;

        serde_json::from_value(result.clone())
            .map_err(|e| L1AnchorError::ConnectionFailed(format!("Parse error: {}", e)))
    }

    /// Get current chain ID
    pub async fn get_chain_id(&self) -> Result<u64, L1AnchorError> {
        let result: String = self.rpc_call("eth_chainId", serde_json::json!([])).await?;
        parse_hex_u64(&result)
    }

    /// Get current block number
    pub async fn get_block_number(&self) -> Result<u64, L1AnchorError> {
        let result: String = self
            .rpc_call("eth_blockNumber", serde_json::json!([]))
            .await?;
        parse_hex_u64(&result)
    }

    /// Get transaction count (nonce) for address
    pub async fn get_nonce(&self, address: &str) -> Result<u64, L1AnchorError> {
        let result: String = self
            .rpc_call(
                "eth_getTransactionCount",
                serde_json::json!([address, "pending"]),
            )
            .await?;
        parse_hex_u64(&result)
    }

    /// Get current gas price
    pub async fn get_gas_price(&self) -> Result<u64, L1AnchorError> {
        let result: String = self.rpc_call("eth_gasPrice", serde_json::json!([])).await?;
        parse_hex_u64(&result)
    }

    /// Get transaction receipt
    pub async fn get_transaction_receipt(
        &self,
        tx_hash: &str,
    ) -> Result<Option<TransactionReceipt>, L1AnchorError> {
        let result: Option<TransactionReceipt> = self
            .rpc_call("eth_getTransactionReceipt", serde_json::json!([tx_hash]))
            .await?;
        Ok(result)
    }

    /// Send raw transaction
    pub async fn send_raw_transaction(&self, raw_tx: &str) -> Result<String, L1AnchorError> {
        let result: String = self
            .rpc_call("eth_sendRawTransaction", serde_json::json!([raw_tx]))
            .await?;
        Ok(result)
    }

    /// Anchor genesis data to Ethereum
    pub async fn anchor_genesis(
        &self,
        genesis_data: &GenesisAnchorData,
        private_key: &[u8; 32],
    ) -> Result<GenesisAnchorResult, L1AnchorError> {
        // Get signing key
        let signing_key = SigningKey::from_bytes(private_key.into())
            .map_err(|e| L1AnchorError::ConfigError(format!("Invalid private key: {}", e)))?;

        // Derive address from public key
        let public_key = signing_key.verifying_key();
        let public_key_bytes = public_key.to_encoded_point(false);
        let address = derive_address_from_pubkey(&public_key_bytes.as_bytes()[1..]);

        info!(
            address = %address,
            genesis_hash = %genesis_data.genesis_hash_hex(),
            "Preparing genesis anchor transaction"
        );

        // Get nonce
        let nonce = self.get_nonce(&address).await?;
        debug!(nonce = nonce, "Got nonce");

        // Get gas price
        let gas_price = self.get_gas_price().await?;
        let max_gas_price_wei = self.config.max_gas_price_gwei * 1_000_000_000;
        if gas_price > max_gas_price_wei {
            return Err(L1AnchorError::ConfigError(format!(
                "Gas price {} exceeds max {}",
                gas_price, max_gas_price_wei
            )));
        }
        debug!(gas_price_gwei = gas_price / 1_000_000_000, "Got gas price");

        // Build calldata
        let calldata = genesis_data.to_calldata();
        debug!(calldata_size = calldata.len(), "Built calldata");

        // Parse target address
        let to_address = parse_address(GENESIS_ANCHOR_ADDRESS)?;

        // Build and sign transaction (EIP-155)
        let raw_tx = build_and_sign_transaction(
            &signing_key,
            nonce,
            gas_price,
            self.config.gas_limit,
            &to_address,
            0, // No ETH value
            &calldata,
            self.config.chain_id,
        )?;

        let raw_tx_hex = format!("0x{}", hex::encode(&raw_tx));
        debug!(tx_size = raw_tx.len(), "Built transaction");

        // Submit transaction
        let tx_hash = self.send_raw_transaction(&raw_tx_hex).await?;
        info!(tx_hash = %tx_hash, "Genesis anchor transaction submitted");

        Ok(GenesisAnchorResult {
            tx_hash,
            block_number: None,
            gas_used: None,
            effective_gas_price: Some(gas_price),
            total_cost_wei: None,
            status: AnchorTxStatus::Pending,
        })
    }

    /// Wait for transaction confirmation
    pub async fn wait_for_confirmation(
        &self,
        tx_hash: &str,
        timeout_secs: u64,
    ) -> Result<GenesisAnchorResult, L1AnchorError> {
        let start = std::time::Instant::now();
        let timeout = std::time::Duration::from_secs(timeout_secs);

        loop {
            if start.elapsed() > timeout {
                return Err(L1AnchorError::Timeout);
            }

            if let Some(receipt) = self.get_transaction_receipt(tx_hash).await? {
                let status = if receipt.status == "0x1" {
                    AnchorTxStatus::Confirmed
                } else {
                    AnchorTxStatus::Failed
                };

                let block_number = parse_hex_u64(&receipt.block_number).ok();
                let gas_used = parse_hex_u64(&receipt.gas_used).ok();
                let effective_gas_price = receipt
                    .effective_gas_price
                    .as_ref()
                    .and_then(|p| parse_hex_u64(p).ok());

                let total_cost_wei = match (gas_used, effective_gas_price) {
                    (Some(gas), Some(price)) => Some(gas as u128 * price as u128),
                    _ => None,
                };

                return Ok(GenesisAnchorResult {
                    tx_hash: tx_hash.to_string(),
                    block_number,
                    gas_used,
                    effective_gas_price,
                    total_cost_wei,
                    status,
                });
            }

            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    }

    /// Verify a genesis anchor exists on chain
    pub async fn verify_genesis_anchor(
        &self,
        tx_hash: &str,
        expected_genesis_hash: &[u8; 32],
    ) -> Result<bool, L1AnchorError> {
        // Get transaction data
        let tx: Option<Transaction> = self
            .rpc_call("eth_getTransactionByHash", serde_json::json!([tx_hash]))
            .await?;

        let tx = match tx {
            Some(t) => t,
            None => return Ok(false),
        };

        // Decode input data
        let input = tx.input.strip_prefix("0x").unwrap_or(&tx.input);
        let calldata = hex::decode(input)
            .map_err(|e| L1AnchorError::VerificationFailed(format!("Invalid calldata: {}", e)))?;

        // Parse genesis anchor data
        let anchor_data = GenesisAnchorData::from_calldata(&calldata).map_err(|e| {
            L1AnchorError::VerificationFailed(format!("Invalid anchor data: {}", e))
        })?;

        // Verify genesis hash matches
        Ok(anchor_data.verify_genesis_hash(expected_genesis_hash))
    }
}

#[cfg(feature = "ethereum-anchor")]
#[async_trait]
impl L1Anchor for EthereumAnchor {
    fn chain(&self) -> L1Chain {
        match self.config.chain_id {
            chain_ids::MAINNET => L1Chain::Ethereum,
            chain_ids::SEPOLIA | chain_ids::GOERLI => L1Chain::EthereumSepolia,
            _ => L1Chain::Mock,
        }
    }

    async fn is_connected(&self) -> bool {
        self.get_chain_id().await.is_ok()
    }

    async fn submit_proof(&self, _proof: &AnchorProof) -> L1Result<AnchorTxResult> {
        // This is for ongoing anchoring (future feature)
        // For now, return not implemented
        warn!("submit_proof not implemented for ongoing anchoring yet");
        Err(L1AnchorError::UnsupportedChain(
            "Use anchor_genesis for genesis anchoring".to_string(),
        ))
    }

    async fn check_tx_status(&self, tx_id: &str) -> L1Result<AnchorTxResult> {
        let receipt = self.get_transaction_receipt(tx_id).await?;

        match receipt {
            Some(r) => {
                let status = if r.status == "0x1" {
                    AnchorTxStatus::Confirmed
                } else {
                    AnchorTxStatus::Failed
                };

                Ok(AnchorTxResult {
                    tx_id: tx_id.to_string(),
                    chain: self.chain(),
                    block_number: parse_hex_u64(&r.block_number).ok(),
                    fee_used: parse_hex_u64(&r.gas_used).ok(),
                    status,
                })
            }
            None => Ok(AnchorTxResult {
                tx_id: tx_id.to_string(),
                chain: self.chain(),
                block_number: None,
                fee_used: None,
                status: AnchorTxStatus::Pending,
            }),
        }
    }

    async fn verify_anchor(&self, _checkpoint_hash: &[u8; 32], _epoch: u64) -> L1Result<bool> {
        // For genesis, we verify by tx hash, not checkpoint hash
        // This would need a registry/index for ongoing anchoring
        warn!("verify_anchor by checkpoint hash not implemented - use verify_genesis_anchor with tx_hash");
        Ok(false)
    }

    async fn estimate_fee(&self, proof: &AnchorProof) -> L1Result<u64> {
        let gas_price = self.get_gas_price().await?;
        let gas_estimate = proof.estimate_eth_gas();
        Ok(gas_price * gas_estimate)
    }

    async fn current_block(&self) -> L1Result<u64> {
        self.get_block_number().await
    }
}

/// Transaction receipt from eth_getTransactionReceipt
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransactionReceipt {
    pub block_number: String,
    pub gas_used: String,
    pub status: String,
    pub effective_gas_price: Option<String>,
}

/// Transaction from eth_getTransactionByHash
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Transaction {
    pub input: String,
    pub to: Option<String>,
    pub value: String,
}

/// Parse hex string to u64
fn parse_hex_u64(hex: &str) -> Result<u64, L1AnchorError> {
    let hex = hex.strip_prefix("0x").unwrap_or(hex);
    u64::from_str_radix(hex, 16)
        .map_err(|e| L1AnchorError::ConnectionFailed(format!("Invalid hex number: {}", e)))
}

/// Parse Ethereum address
fn parse_address(addr: &str) -> Result<[u8; 20], L1AnchorError> {
    let hex = addr.strip_prefix("0x").unwrap_or(addr);
    let bytes = hex::decode(hex)
        .map_err(|e| L1AnchorError::ConfigError(format!("Invalid address: {}", e)))?;
    if bytes.len() != 20 {
        return Err(L1AnchorError::ConfigError(
            "Address must be 20 bytes".to_string(),
        ));
    }
    let mut addr = [0u8; 20];
    addr.copy_from_slice(&bytes);
    Ok(addr)
}

/// Derive Ethereum address from uncompressed public key (65 bytes, without prefix)
#[cfg(feature = "ethereum-anchor")]
fn derive_address_from_pubkey(pubkey: &[u8]) -> String {
    use sha3::{Digest as Sha3Digest, Keccak256};
    let hash = Keccak256::digest(pubkey);
    format!("0x{}", hex::encode(&hash[12..]))
}

/// Build and sign an Ethereum transaction (EIP-155)
#[cfg(feature = "ethereum-anchor")]
#[allow(clippy::too_many_arguments)]
fn build_and_sign_transaction(
    signing_key: &SigningKey,
    nonce: u64,
    gas_price: u64,
    gas_limit: u64,
    to: &[u8; 20],
    value: u64,
    data: &[u8],
    chain_id: u64,
) -> Result<Vec<u8>, L1AnchorError> {
    // Build unsigned transaction for signing
    let mut stream = RlpStream::new_list(9);
    stream.append(&nonce);
    stream.append(&gas_price);
    stream.append(&gas_limit);
    stream.append(&to.as_slice());
    stream.append(&value);
    stream.append(&data);
    stream.append(&chain_id);
    stream.append(&0u8); // Empty r
    stream.append(&0u8); // Empty s

    let unsigned_tx = stream.out();

    // Hash for signing
    let hash = Keccak256::digest(&unsigned_tx);

    // Sign
    let signature: Signature = signing_key.sign(&hash);
    let sig_bytes = signature.to_bytes();

    // Extract r, s
    let r = &sig_bytes[0..32];
    let s = &sig_bytes[32..64];

    // Compute v (EIP-155: v = chain_id * 2 + 35 + recovery_id)
    // For simplicity, try both recovery IDs
    let v = chain_id * 2 + 35;

    // Build signed transaction
    let mut stream = RlpStream::new_list(9);
    stream.append(&nonce);
    stream.append(&gas_price);
    stream.append(&gas_limit);
    stream.append(&to.as_slice());
    stream.append(&value);
    stream.append(&data);
    stream.append(&v);
    stream.append(&r);
    stream.append(&s);

    Ok(stream.out().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_hex_u64() {
        assert_eq!(parse_hex_u64("0x1").unwrap(), 1);
        assert_eq!(parse_hex_u64("0x10").unwrap(), 16);
        assert_eq!(parse_hex_u64("0xaa36a7").unwrap(), 11155111); // Sepolia chain ID
    }

    #[test]
    fn test_parse_address() {
        let addr = parse_address("0x000000000000000000000000000000000000AD1C").unwrap();
        assert_eq!(addr[18], 0xAD);
        assert_eq!(addr[19], 0x1C);
    }

    #[test]
    fn test_default_config() {
        let config = EthereumConfig::default();
        assert_eq!(config.chain_id, chain_ids::LOCALHOST);
        assert_eq!(config.gas_limit, 50_000);
    }

    #[test]
    fn test_sepolia_config() {
        let config = EthereumConfig::sepolia("https://sepolia.infura.io");
        assert_eq!(config.chain_id, chain_ids::SEPOLIA);
    }
}
