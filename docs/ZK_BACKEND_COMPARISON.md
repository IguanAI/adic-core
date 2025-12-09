# ZK Backend Comparison for ADIC PoUW Verification

## Overview

This document compares ZK proof systems for ADIC's Proof of Useful Work (PoUW) verification. The system needs to verify that computational work was performed correctly without re-executing the computation.

## Requirements

| Requirement | Priority | Notes |
|-------------|----------|-------|
| Proof verification speed | HIGH | Must verify in <100ms for consensus |
| Proof size | MEDIUM | Smaller is better for network bandwidth |
| Rust support | HIGH | Must integrate with existing codebase |
| Circuit complexity | MEDIUM | Need to prove ML inference results |
| Developer experience | MEDIUM | Team expertise and learning curve |
| Ecosystem maturity | HIGH | Production-ready, audited code |

## Candidates

### 1. Halo2 (zcash/halo2)

**Architecture**: Custom circuit DSL, PLONK-based, no trusted setup

**Pros**:
- No trusted setup required (transparent)
- Excellent Rust support (native)
- Battle-tested in Zcash production
- Fine-grained control over circuit design
- Recursive proof composition possible
- Active development and community

**Cons**:
- Steep learning curve for circuit development
- Requires deep understanding of PLONKish arithmetization
- Circuit development is manual and error-prone
- Longer development time for complex circuits

**Verification Performance**:
- ~10-50ms for typical circuits
- Proof size: ~5-10 KB

**Best For**: Teams with ZK expertise needing maximum control

### 2. SP1 (Succinct Labs)

**Architecture**: zkVM that executes Rust/RISC-V programs

**Pros**:
- Write circuits in normal Rust code
- No ZK expertise required for basic use
- Rapid development cycle
- Supports arbitrary Rust programs
- Growing ecosystem and tooling
- Precompiles for common operations (SHA, ECDSA, etc.)

**Cons**:
- Higher proving costs than custom circuits
- Less control over optimization
- Newer, less battle-tested than Halo2
- Proving time can be significant for large programs

**Verification Performance**:
- ~50-200ms verification
- Proof size: ~100-500 KB (STARK-based)

**Best For**: Rapid prototyping, teams without ZK expertise

### 3. Risc0

**Architecture**: zkVM based on RISC-V, STARK proofs

**Pros**:
- Execute any Rust code in zkVM
- Good developer experience
- Well-documented
- Active development
- Supports recursion and composition
- Bonsai proving network available

**Cons**:
- Larger proof sizes (STARK-based)
- Verification more expensive than SNARKs
- Proving time can be long
- Less mature than Halo2

**Verification Performance**:
- ~100-300ms verification
- Proof size: ~200KB-1MB

**Best For**: General-purpose zkVM applications

## Comparison Matrix

| Feature | Halo2 | SP1 | Risc0 |
|---------|-------|-----|-------|
| Proof System | PLONK | STARK | STARK |
| Trusted Setup | No | No | No |
| Verification Time | 10-50ms | 50-200ms | 100-300ms |
| Proof Size | 5-10 KB | 100-500 KB | 200KB-1MB |
| Dev Experience | Hard | Easy | Medium |
| Rust Support | Native | Native | Native |
| Circuit Model | Manual DSL | Write Rust | Write Rust |
| Maturity | High | Medium | Medium |
| Recursion | Yes | Yes | Yes |

## ADIC-Specific Considerations

### PoUW Verification Requirements

1. **ML Inference Verification**: Prove that model inference was computed correctly
2. **Input Binding**: Prove computation used correct input data
3. **Output Commitment**: Commit to output before revealing
4. **Resource Bounds**: Prove execution stayed within limits

### Recommended Approach: Hybrid Strategy

Given ADIC's requirements, we recommend a **phased approach**:

#### Phase 1: SP1 for Rapid Development
- Use SP1 to quickly implement PoUW verification
- Write verification logic in standard Rust
- Focus on correctness over optimization
- Timeline: 2-4 weeks

#### Phase 2: Halo2 for Production (Optional)
- If SP1 performance is insufficient, migrate critical paths to Halo2
- Custom circuits for hot paths (ML inference verification)
- Keep SP1 for complex/infrequent operations
- Timeline: 4-8 weeks additional

### Implementation Architecture

```
┌─────────────────────────────────────────────┐
│           ZKProofVerifier Trait             │
├─────────────────────────────────────────────┤
│  fn verify(proof, inputs, vk) -> bool       │
│  fn proof_type() -> ProofType               │
│  fn verification_key() -> &[u8]             │
└─────────────────────────────────────────────┘
         ▲              ▲              ▲
         │              │              │
    ┌────┴────┐   ┌────┴────┐   ┌────┴────┐
    │  Halo2  │   │   SP1   │   │  Risc0  │
    │Verifier │   │Verifier │   │Verifier │
    └─────────┘   └─────────┘   └─────────┘
```

## Decision

**Primary: SP1**

Rationale:
1. Fastest path to production-ready ZK verification
2. Can write verification logic in familiar Rust
3. No need to learn PLONKish arithmetization
4. Proof sizes acceptable for our use case
5. Verification times within requirements (<200ms)
6. Can migrate to Halo2 later if optimization needed

**Fallback: Halo2**

Use Halo2 custom circuits if:
- SP1 verification time exceeds 200ms threshold
- Proof sizes cause network congestion
- Need sub-50ms verification for high-throughput scenarios

## Next Steps

1. Add SP1 dependencies to `adic-pouw/Cargo.toml`
2. Create `SP1Verifier` implementing `ZKProofVerifier` trait
3. Implement basic PoUW circuit in SP1
4. Benchmark verification performance
5. Iterate based on results

## References

- [Halo2 Book](https://zcash.github.io/halo2/)
- [SP1 Documentation](https://docs.succinct.xyz/)
- [Risc0 Documentation](https://dev.risczero.com/)
- [ZK Proof Systems Comparison](https://github.com/matter-labs/awesome-zero-knowledge-proofs)
