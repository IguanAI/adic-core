# L1 Anchoring Design Document

## Overview

This document describes the design for ADIC's L1 anchoring system, which allows finality proofs to be posted to external Layer 1 blockchains (Ethereum, Bitcoin) for additional security guarantees.

Per ADIC-DAG paper §8: Optional L1 anchoring provides additional finality guarantees by posting succinct proofs to external chains.

## Motivation

While ADIC's native finality mechanisms (F1 k-core, F2 persistent homology) provide strong guarantees within the network, L1 anchoring offers:

1. **External Verification**: Third parties can verify ADIC finality without running a full node
2. **Bridge Security**: Cross-chain bridges can verify finality before releasing funds
3. **Audit Trail**: Immutable record of finality decisions on established chains
4. **Defense in Depth**: Additional security layer against network-level attacks

## Architecture

### Components

```
┌─────────────────────────────────────────────────────────────┐
│                     ADIC Finality Engine                     │
├─────────────────────────────────────────────────────────────┤
│  F1 K-Core │  F2 Persistent Homology │  Checkpoint Builder  │
└─────────────┬───────────────────────────────────────────────┘
              │
              ▼
┌─────────────────────────────────────────────────────────────┐
│                    L1 Anchor Manager                         │
├─────────────────────────────────────────────────────────────┤
│  Proof Builder  │  Chain Adapters  │  Status Monitor        │
└─────────────────┬───────────────────────────────────────────┘
                  │
         ┌───────┴───────┐
         ▼               ▼
┌────────────────┐ ┌────────────────┐
│   Ethereum     │ │    Bitcoin     │
│   Adapter      │ │    Adapter     │
├────────────────┤ ├────────────────┤
│ - Calldata     │ │ - OP_RETURN    │
│ - Blob (EIP-4844)│ │ - Inscription │
│ - Contract     │ │ - SPV Proof   │
└────────────────┘ └────────────────┘
```

### Proof Structure

An L1 anchor proof contains:

```rust
pub struct AnchorProof {
    /// Merkle root of finalized messages
    pub checkpoint_hash: [u8; 32],

    /// Epoch number for ordering
    pub epoch: u64,

    /// Finality evidence (F1 or F2)
    pub finality_witness: FinalityWitness,

    /// BLS threshold signature from committee
    pub signature: ThresholdSignature,
}
```

### Finality Witness Types

```rust
pub enum FinalityWitness {
    /// F1: K-core based finality
    F1 {
        k: u32,           // K-core parameter
        depth: u32,       // Depth in DAG
        committee_size: u32,
    },

    /// F2: Persistent homology finality
    F2 {
        beta_0: u32,      // Connected components
        beta_1: u32,      // Loops/cycles
        epsilon: f32,     // Stability threshold
        bottleneck_dist: f32,
    },

    /// Combined F1 ∧ F2 for maximum security
    Composite {
        f1: Box<FinalityWitness>,
        f2: Box<FinalityWitness>,
    },
}
```

## Chain-Specific Implementation

### Ethereum

#### Submission Methods

1. **Calldata** (Current Default)
   - Cheapest for small proofs (<1KB)
   - ~16 gas per byte + 21K base
   - Estimated cost: ~50K-100K gas per anchor

2. **Blob Submission** (EIP-4844)
   - More economical for larger proofs (>4KB)
   - ~1 gas per byte via blob
   - Requires blob-aware infrastructure

3. **Verification Contract**
   - On-chain verification of BLS signatures
   - Enables automated bridge releases
   - Higher initial gas, lower verification cost

#### Contract Interface

```solidity
interface IADICFinality {
    /// Submit finality proof
    function submitProof(
        bytes32 checkpointHash,
        uint64 epoch,
        bytes calldata witnessData,
        bytes calldata blsSignature
    ) external;

    /// Verify a checkpoint was finalized
    function isFinalized(
        bytes32 checkpointHash,
        uint64 epoch
    ) external view returns (bool);

    /// Get latest anchored epoch
    function latestEpoch() external view returns (uint64);
}
```

### Bitcoin

#### Submission Methods

1. **OP_RETURN** (Current Default)
   - Up to 80 bytes per output
   - ~20-30 sats/vbyte
   - Sufficient for checkpoint hash + epoch

2. **Inscription** (Ordinals)
   - Larger data capacity
   - Higher cost
   - Permanent witness data

#### Data Format

```
OP_RETURN <magic: "ADIC"> <version: 1> <epoch: 8 bytes> <hash: 32 bytes>
```

Total: 45 bytes in OP_RETURN

## Cost Analysis

### Ethereum (As of 2024)

| Method | Data Size | Gas Cost | USD (@ 30 gwei, $3K ETH) |
|--------|-----------|----------|--------------------------|
| Calldata | 100 bytes | ~50K | ~$4.50 |
| Calldata | 500 bytes | ~100K | ~$9.00 |
| Blob | 4KB | ~21K + blob fee | ~$2.00 |
| Contract Deploy | - | ~500K | ~$45.00 |

### Bitcoin (As of 2024)

| Method | Data Size | vBytes | USD (@ 20 sat/vB, $100K BTC) |
|--------|-----------|--------|------------------------------|
| OP_RETURN | 45 bytes | ~90 vB | ~$1.80 |
| OP_RETURN | 80 bytes | ~130 vB | ~$2.60 |

### Anchoring Strategy

Recommended anchoring frequency based on security requirements:

| Security Level | Frequency | Monthly Cost (ETH) | Monthly Cost (BTC) |
|---------------|-----------|--------------------|--------------------|
| Low | Every 100 epochs | ~$135 | ~$54 |
| Medium | Every 10 epochs | ~$1,350 | ~$540 |
| High | Every epoch | ~$13,500 | ~$5,400 |

## Implementation Status

### Completed (v0.3)

- [x] L1Anchor trait definition
- [x] MockL1Anchor for testing
- [x] AnchorProof structure
- [x] FinalityWitness encoding
- [x] Gas/vbyte estimation
- [x] Unit tests (8 tests)

### Planned (v0.4+)

- [ ] Ethereum calldata adapter
- [ ] Bitcoin OP_RETURN adapter
- [ ] Ethereum verification contract
- [ ] Automatic anchoring daemon
- [ ] Cost optimization strategies
- [ ] Multi-chain support interface

## API Reference

### L1Anchor Trait

```rust
#[async_trait]
pub trait L1Anchor: Send + Sync {
    /// Submit a finality proof to L1
    async fn submit_proof(&self, proof: &AnchorProof) -> L1Result<AnchorTxResult>;

    /// Check transaction status
    async fn check_tx_status(&self, tx_id: &str) -> L1Result<AnchorTxResult>;

    /// Verify an anchor exists on L1
    async fn verify_anchor(&self, checkpoint_hash: &[u8; 32], epoch: u64) -> L1Result<bool>;

    /// Get chain identifier
    fn chain(&self) -> L1Chain;

    /// Estimate submission cost
    fn estimate_cost(&self, proof: &AnchorProof) -> CostEstimate;
}
```

### Error Types

```rust
pub enum L1AnchorError {
    /// Connection to L1 node failed
    ConnectionFailed(String),

    /// Transaction submission failed
    SubmissionFailed(String),

    /// Transaction not found
    TxNotFound(String),

    /// Insufficient funds for submission
    InsufficientFunds { required: u64, available: u64 },

    /// Invalid proof format
    InvalidProof(String),

    /// Chain-specific error
    ChainError { chain: L1Chain, message: String },

    /// Timeout waiting for confirmation
    Timeout { tx_id: String, elapsed_ms: u64 },
}
```

## Security Considerations

### Trust Assumptions

1. **L1 Security**: Anchoring inherits security properties of the target L1
2. **Committee Honesty**: BLS threshold requires honest committee majority
3. **Liveness**: L1 must be available for anchoring (degraded mode if unavailable)

### Attack Vectors

| Attack | Mitigation |
|--------|------------|
| False proof submission | BLS threshold signature verification |
| Proof withholding | Multiple independent anchoring services |
| L1 reorg | Wait for sufficient confirmations |
| Signature forgery | Cryptographically secure BLS scheme |

### Operational Security

- Private keys for L1 submission stored in HSM/secure enclave
- Multi-sig for high-value anchoring operations
- Rate limiting to prevent drain attacks
- Monitoring for anchor failures

## Configuration

### Node Configuration

```toml
[l1_anchor]
# Enable L1 anchoring
enabled = false

# Primary chain for anchoring
primary_chain = "ethereum"  # or "bitcoin"

# Anchoring frequency (epochs)
anchor_interval = 10

# Maximum gas price (gwei) for Ethereum
max_gas_price = 100

# Confirmation blocks to wait
confirmations = 12

# Ethereum RPC endpoint
ethereum_rpc = "https://eth-mainnet.example.com"

# Bitcoin RPC endpoint
bitcoin_rpc = "https://btc-mainnet.example.com"
```

## Future Extensions

### Multi-Chain Support

The trait-based design allows easy addition of new L1 targets:

- Solana (via Wormhole integration)
- Cosmos (via IBC)
- Polkadot (via XCM)

### ZK-Compressed Proofs

Future integration with ZK proving systems could enable:

- Succinct proofs (~256 bytes vs current ~500 bytes)
- On-chain verification without full signature data
- Recursive proof composition

### Decentralized Anchoring

Committee-based anchoring service where:

- Multiple operators submit anchors
- First valid anchor is canonical
- Rewards distributed for successful anchoring

## References

1. ADIC-DAG Paper §8: L1 Anchoring Protocol
2. EIP-4844: Shard Blob Transactions
3. BIP-141: Segregated Witness
4. BLS12-381 Signature Scheme

## Appendix: Calldata Encoding

### Proof Encoding Format

```
[0:32]   checkpoint_hash (32 bytes)
[32:40]  epoch (8 bytes, big-endian)
[40:41]  witness_type (1 byte: 0=F1, 1=F2, 2=Composite)
[41:N]   witness_data (variable)
[N:N+96] bls_signature (96 bytes)
```

### F1 Witness Encoding

```
[0:4]  k (4 bytes)
[4:8]  depth (4 bytes)
[8:12] committee_size (4 bytes)
```

### F2 Witness Encoding

```
[0:4]   beta_0 (4 bytes)
[4:8]   beta_1 (4 bytes)
[8:12]  epsilon (4 bytes, f32)
[12:16] bottleneck_dist (4 bytes, f32)
```
