# ADIC Architecture

## System Overview

ADIC is a DAG-based consensus protocol with p-adic mathematics for finality determination.

## Trust Boundaries

```
┌─────────────────────────────────────────────────────────────────┐
│                       EXTERNAL BOUNDARY                          │
│  Untrusted input from internet, must validate everything         │
├─────────────────────────────────────────────────────────────────┤
│                                                                  │
│  ┌──────────────┐  ┌──────────────────┐  ┌─────────────────┐   │
│  │  HTTP API    │  │  P2P Network     │  │  CLI Interface  │   │
│  │  Port 8080   │  │  Ports 9000/9001 │  │  Local Only     │   │
│  │              │  │                  │  │                 │   │
│  │  • Rate      │  │  • PoW handshake │  │  • Trusted      │   │
│  │    limited   │  │  • Genesis       │  │    local user   │   │
│  │  • Optional  │  │    attestation   │  │                 │   │
│  │    JWT auth  │  │  • Message size  │  │                 │   │
│  │  • Size      │  │    limits        │  │                 │   │
│  │    limits    │  │                  │  │                 │   │
│  └──────────────┘  └──────────────────┘  └─────────────────┘   │
│                                                                  │
└──────────────────────────────┬───────────────────────────────────┘
                               │
                               ▼
┌─────────────────────────────────────────────────────────────────┐
│                      VALIDATION LAYER                            │
│  Cryptographic verification and consensus rule enforcement       │
├─────────────────────────────────────────────────────────────────┤
│                                                                  │
│  ┌──────────────────────────────────────────────────────────┐   │
│  │                    adic-consensus                         │   │
│  │                                                           │   │
│  │  • C1: Per-axis acyclicity                               │   │
│  │  • C2: Cross-axis conflict detection                     │   │
│  │  • C3: Parent validation                                 │   │
│  │  • Energy descent ordering                               │   │
│  │  • Deposit verification                                  │   │
│  └──────────────────────────────────────────────────────────┘   │
│                                                                  │
│  ┌──────────────────────────────────────────────────────────┐   │
│  │                     adic-crypto                           │   │
│  │                                                           │   │
│  │  • Ed25519 signature verification                        │   │
│  │  • BLS threshold signatures (3-of-4)                     │   │
│  │  • X25519 key exchange                                   │   │
│  │  • Blake3 hashing                                        │   │
│  └──────────────────────────────────────────────────────────┘   │
│                                                                  │
└──────────────────────────────┬───────────────────────────────────┘
                               │
                               ▼
┌─────────────────────────────────────────────────────────────────┐
│                        TRUSTED CORE                              │
│  Internal operations, trusted after validation                   │
├─────────────────────────────────────────────────────────────────┤
│                                                                  │
│  ┌────────────────┐  ┌────────────────┐  ┌─────────────────┐   │
│  │  adic-finality │  │ adic-economics │  │  adic-storage   │   │
│  │                │  │                │  │                 │   │
│  │  • k-core      │  │  • Balances    │  │  • RocksDB      │   │
│  │  • F2 homology │  │  • Deposits    │  │  • Persistence  │   │
│  │  • Bottleneck  │  │  • Transfers   │  │                 │   │
│  └────────────────┘  └────────────────┘  └─────────────────┘   │
│                                                                  │
│  ┌────────────────┐  ┌────────────────┐  ┌─────────────────┐   │
│  │   adic-mrw     │  │adic-governance │  │   adic-pouw     │   │
│  │                │  │                │  │                 │   │
│  │  • Random walk │  │  • Proposals   │  │  • Task exec    │   │
│  │  • Selection   │  │  • Voting      │  │  • Verification │   │
│  │  • Diversity   │  │  • Treasury    │  │  • Receipts     │   │
│  └────────────────┘  └────────────────┘  └─────────────────┘   │
│                                                                  │
└─────────────────────────────────────────────────────────────────┘
```

## Module Dependencies

```
adic-node (application)
    ├── adic-network (P2P communication)
    ├── adic-consensus (consensus rules)
    │   ├── adic-crypto (cryptographic primitives)
    │   └── adic-types (data structures)
    ├── adic-finality (finality determination)
    │   └── adic-math (p-adic mathematics)
    ├── adic-economics (token economics)
    │   └── adic-storage (persistence)
    ├── adic-governance (on-chain governance)
    ├── adic-pouw (proof of useful work)
    └── adic-mrw (Metropolis random walk)
```

## Data Flow

1. **Message Submission**
   - Client submits message via HTTP API or P2P
   - Rate limiting applied at network boundary
   - Size validation before parsing
   - Signature verification
   - Consensus rule validation (C1, C2, C3)
   - Energy descent calculation
   - Storage in DAG

2. **Finality Determination**
   - k-core decomposition identifies stable core
   - F2 homology provides mathematical proof
   - Bottleneck distance ensures irreversibility
   - Finalized messages become immutable

3. **Economic Operations**
   - Deposits required for message submission
   - Balance tracking per address
   - Transfer validation
   - Treasury management for governance

## Security Boundaries Summary

| Boundary | Protection |
|----------|-----------|
| Network Edge | Rate limiting, PoW handshake, size limits |
| API Layer | JWT auth (optional), request validation |
| Consensus | Cryptographic signatures, rule enforcement |
| Storage | RocksDB ACID guarantees |
