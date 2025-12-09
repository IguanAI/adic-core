# ADIC Threat Model

This document outlines the security threats, attack vectors, and mitigations implemented in the ADIC consensus protocol.

## Trust Boundaries

```
┌─────────────────────────────────────────────────────────────┐
│                    EXTERNAL BOUNDARY                         │
├─────────────────────────────────────────────────────────────┤
│  HTTP API (8080)  │  P2P Network (9000/9001)  │  CLI        │
│  - Rate limited   │  - PoW handshake          │  - Local    │
│  - Optional auth  │  - Genesis attestation    │             │
└─────────────────────────────────────────────────────────────┘
                              │
                              ▼
┌─────────────────────────────────────────────────────────────┐
│                    VALIDATION LAYER                          │
│  adic-consensus: C1/C2/C3 checks, signature verification    │
│  adic-crypto: Ed25519, BLS threshold, X25519                │
└─────────────────────────────────────────────────────────────┘
                              │
                              ▼
┌─────────────────────────────────────────────────────────────┐
│                    TRUSTED CORE                              │
│  adic-finality: k-core, F2 homology                         │
│  adic-economics: Balance management, deposits               │
│  adic-storage: RocksDB persistence                          │
└─────────────────────────────────────────────────────────────┘
```

## Attack Vectors and Mitigations

### 1. Network Layer Attacks

#### 1.1 Eclipse Attack
**Threat**: Attacker isolates a node by controlling all its peer connections.

**Mitigations**:
- Genesis attestation required for bootstrap nodes (3-of-4 BLS threshold)
- Peer diversity enforcement via MRW selector
- Connection limits per IP prefix
- Peer reputation scoring

**Audit Test**: `eclipse_storm_audit_test.rs`

#### 1.2 Storm Attack (Message Flooding)
**Threat**: Attacker floods network with valid but low-value messages.

**Mitigations**:
- Per-peer rate limiting (100 msg/sec default)
- Gossipsub score-based filtering (mesh_n=12)
- Message size limits (65KB max)
- Deposit requirements for message submission

**Audit Test**: `eclipse_storm_audit_test.rs`

#### 1.3 Serialization DoS
**Threat**: Malformed messages cause excessive CPU/memory usage during parsing.

**Mitigations**:
- Maximum message size enforced before parsing
- Bounded deserialization with size limits
- Timeout on parsing operations

**Audit Test**: `serialization_dos_audit_test.rs`

### 2. Consensus Layer Attacks

#### 2.1 Sybil Attack
**Threat**: Attacker creates many identities to gain disproportionate influence.

**Mitigations**:
- Deposit requirements (0.1 ADIC minimum)
- Reputation decay over time
- Stake-weighted voting in governance
- MRW random walk diversity requirements

**Audit Test**: `reputation_sybil_audit_test.rs`, `sybil_resistance_audit_test.rs`

#### 2.2 Double-Spend Attack
**Threat**: Attacker attempts to spend same funds twice via conflicting messages.

**Mitigations**:
- C1 check: Per-axis acyclicity enforcement
- C2 check: Cross-axis conflict detection
- C3 check: Parent message validation
- Energy descent ordering

**Audit Test**: `per_axis_acyclicity_test.rs`, `admissibility_fuzz_test.rs`

#### 2.3 Deposit State Manipulation
**Threat**: Attacker manipulates deposit records to gain illegitimate access.

**Mitigations**:
- Cryptographic binding of deposits to public keys
- Immutable deposit history in finalized messages
- Balance verification before operations

**Audit Test**: `deposit_state_audit_test.rs`

#### 2.4 Energy Descent Manipulation
**Threat**: Attacker attempts to manipulate message ordering.

**Mitigations**:
- Deterministic energy calculation
- Parent energy validation
- Monotonic descent requirement

**Audit Test**: `energy_descent_audit_test.rs`

### 3. Cryptographic Attacks

#### 3.1 Signature Forgery
**Threat**: Attacker creates valid signatures without private key.

**Mitigations**:
- Ed25519 signatures (128-bit security)
- BLS12-381 for threshold signatures
- Domain separation tags for all signature types

#### 3.2 Key Recovery
**Threat**: Attacker recovers private keys from memory.

**Mitigations**:
- Zeroize on drop for all key material
- Secure key derivation (Argon2id)
- No plaintext key storage

#### 3.3 Threshold Signature Attacks
**Threat**: Attacker compromises threshold signature scheme.

**Mitigations**:
- 3-of-4 threshold for genesis attestation
- Feldman VSS for verifiable secret sharing
- Domain-separated signing

### 4. API Layer Attacks

#### 4.1 Unauthorized Access
**Threat**: Attacker gains admin access to node API.

**Mitigations**:
- JWT authentication (optional, enabled in production)
- Admin token separation
- Rate limiting per IP

#### 4.2 Request Flooding
**Threat**: Attacker overwhelms API with requests.

**Mitigations**:
- Rate limiting: 100 req/min HTTP, 1000 conn WebSocket
- Request size limits
- Connection timeout

### 5. Governance Attacks

#### 5.1 Governance Capture
**Threat**: Attacker gains control of governance decisions.

**Mitigations**:
- Stake-weighted voting
- Proposal deposit requirements
- Multi-phase voting periods
- Parameter bounds validation

#### 5.2 Treasury Drain
**Threat**: Attacker drains treasury via malicious proposals.

**Mitigations**:
- Treasury withdrawal limits
- Cooldown periods
- Multi-signature requirements for large withdrawals

### 6. Finality Attacks

#### 6.1 Finality Delay
**Threat**: Attacker prevents messages from reaching finality.

**Mitigations**:
- k-core decomposition with fallback
- F2 homology finality proofs
- Multiple finality pathways

**Audit Test**: `finality_dual_audit_test.rs`

## Assumptions

1. **Cryptographic Hardness**: Ed25519, BLS12-381, and Blake3 provide their stated security levels.
2. **Network Connectivity**: Honest nodes maintain connections to other honest nodes.
3. **Honest Majority**: Less than 1/3 of stake is controlled by adversaries (BFT threshold).
4. **Clock Synchronization**: Nodes have reasonably synchronized clocks (within minutes).

## Out of Scope

1. **Physical Access**: Physical attacks on node hardware
2. **Side Channels**: Timing attacks, power analysis on local machine
3. **Social Engineering**: Attacks on node operators
4. **Quantum Computing**: Post-quantum cryptography not yet implemented

## Security Testing Coverage

| Module | Audit Test File | Coverage |
|--------|----------------|----------|
| adic-consensus | `admissibility_fuzz_test.rs` | Message validation fuzzing |
| adic-consensus | `deposit_state_audit_test.rs` | Deposit manipulation |
| adic-consensus | `energy_descent_audit_test.rs` | Ordering attacks |
| adic-consensus | `per_axis_acyclicity_test.rs` | Double-spend prevention |
| adic-consensus | `reputation_sybil_audit_test.rs` | Sybil resistance |
| adic-crypto | `security_attacks_test.rs` | Cryptographic attacks |
| adic-finality | `finality_dual_audit_test.rs` | Finality attacks |
| adic-mrw | `sybil_resistance_audit_test.rs` | Random walk diversity |
| adic-network | `eclipse_storm_audit_test.rs` | Network attacks |
| adic-network | `serialization_dos_audit_test.rs` | DoS via malformed data |

## References

- Yellow Paper: Sections on consensus (§5), cryptography (§10), economics (§7)
- SECURITY.md: Vulnerability reporting and response
- AUDIT_CHECKLIST.md: Pre-audit verification steps
