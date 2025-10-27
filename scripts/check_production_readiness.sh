#!/bin/bash
# ADIC Core 0.3.0 Production Readiness Checker
# Validates that critical placeholders are not reachable in production builds

set -e

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

echo "🔍 ADIC Core Production Readiness Check"
echo "========================================"
echo ""

ERRORS=0
WARNINGS=0

# C1: Check for PlaceholderZKVerifier reachability
echo "📋 C1: Checking ZK Verifier..."
if grep -r "PlaceholderZKVerifier" "$PROJECT_ROOT/crates/adic-pouw/src/" --include="*.rs" | grep -v "#\[cfg(any(test, feature = \"dev-placeholders\"))\]" | grep -v "^//" | grep -q "PlaceholderZKVerifier"; then
    echo "❌ CRITICAL: PlaceholderZKVerifier may be reachable in production"
    echo "   Location: crates/adic-pouw/src/validator.rs"
    ((ERRORS++))
else
    echo "✅ PlaceholderZKVerifier properly guarded"
fi

# C2: Check for XOR threshold crypto usage
echo ""
echo "📋 C2: Checking threshold cryptography..."
if grep -r "combine_threshold_keys" "$PROJECT_ROOT/crates/adic-crypto/src/padic_crypto.rs" | grep -v "^//" | grep -q "combined\[i\] \^="; then
    echo "⚠️  WARNING: XOR-based threshold crypto still present"
    echo "   Location: crates/adic-crypto/src/padic_crypto.rs:303-361"
    echo "   Note: Check if this is used in production code paths"
    ((WARNINGS++))
else
    echo "✅ XOR threshold crypto removed or refactored"
fi

# C3: Check for p-adic encryption usage
echo ""
echo "📋 C3: Checking p-adic cryptography usage..."
PADIC_USAGE=$(grep -r "PadicCrypto\|PadicKeyExchange" "$PROJECT_ROOT/crates" --include="*.rs" | grep -v "^//" | grep -v "crates/adic-crypto" | wc -l)
if [ "$PADIC_USAGE" -gt 0 ]; then
    echo "⚠️  WARNING: P-adic crypto used in $PADIC_USAGE locations"
    echo "   Ensure security audit completed before production"
    ((WARNINGS++))
else
    echo "✅ P-adic crypto not used outside crypto crate"
fi

# C4: Check for ML inference placeholder
echo ""
echo "📋 C4: Checking ML inference..."
if grep -A5 "ComputationType::ModelInference" "$PROJECT_ROOT/crates/adic-pouw/src/executor.rs" | grep -q "Placeholder for ML inference"; then
    echo "❌ CRITICAL: ML inference placeholder still active"
    echo "   Location: crates/adic-pouw/src/executor.rs:289-295"
    ((ERRORS++))
else
    echo "✅ ML inference removed or implemented"
fi

# H1: Check for mock quorum nodes
echo ""
echo "📋 H1: Checking quorum selection..."
if grep -r "Mock reputation\|Mock ASN\|Mock regions" "$PROJECT_ROOT/crates/adic-quorum/src/selection.rs" | grep -v "^//"; then
    echo "❌ CRITICAL: Quorum selection uses mock nodes"
    echo "   Location: crates/adic-quorum/src/selection.rs:291-310"
    ((ERRORS++))
else
    echo "✅ Quorum selection uses real node registry"
fi

# H2: Check for VRF fallback
echo ""
echo "📋 H2: Checking VRF challenge generation..."
if grep -A10 "get_canonical_randomness" "$PROJECT_ROOT/crates/adic-storage-market/src/proof.rs" | grep -q "Err(_) =>"; then
    echo "⚠️  WARNING: Deterministic fallback present for VRF challenges"
    echo "   Location: crates/adic-storage-market/src/proof.rs:277-335"
    echo "   Ensure this is acceptable for production"
    ((WARNINGS++))
else
    echo "✅ VRF challenges enforce randomness"
fi

# H3: Check for empty receipt validator nodes
echo ""
echo "📋 H3: Checking receipt validator..."
if grep -r "eligible_nodes = vec!\[\]" "$PROJECT_ROOT/crates/adic-pouw/src/receipt_validator.rs" | grep -v "^//"; then
    echo "❌ CRITICAL: Receipt validator has empty node list"
    echo "   Location: crates/adic-pouw/src/receipt_validator.rs"
    ((ERRORS++))
else
    echo "✅ Receipt validator wired to node registry"
fi

# H4: Check for PoW handshake
echo ""
echo "📋 H4: Checking PoW handshake..."
if grep -r "PoW challenge-response not implemented" "$PROJECT_ROOT/crates/adic-network/src/peer.rs" | grep -v "^//"; then
    echo "⚠️  WARNING: PoW handshake not implemented"
    echo "   Location: crates/adic-network/src/peer.rs"
    echo "   Ensure alternative Sybil resistance is documented"
    ((WARNINGS++))
else
    echo "✅ PoW handshake implemented or alternative documented"
fi

# H5: Check for executor fallback
echo ""
echo "📋 H5: Checking validator executor requirement..."
if grep -A5 "if let Some(ref executor) = self.executor" "$PROJECT_ROOT/crates/adic-pouw/src/validator.rs" | grep -q "Fallback: Proof-based verification"; then
    echo "⚠️  WARNING: Validator has executor fallback path"
    echo "   Location: crates/adic-pouw/src/validator.rs:576-619"
    echo "   Consider enforcing executor requirement in production"
    ((WARNINGS++))
else
    echo "✅ Validator requires executor"
fi

# H6: Check for slashing implementation
echo ""
echo "📋 H6: Checking slashed fund redistribution..."
if grep -A5 "fn slash_provider" "$PROJECT_ROOT/crates/adic-storage-market/src/proof.rs" | grep -q "slashed funds would go to treasury"; then
    echo "⚠️  WARNING: Slashed funds not redistributed"
    echo "   Location: crates/adic-storage-market/src/proof.rs:599-614"
    echo "   Consider implementing treasury transfer"
    ((WARNINGS++))
else
    echo "✅ Slashed funds redistributed to treasury"
fi

# Check for dev-placeholders feature in release builds
echo ""
echo "📋 Checking Cargo.toml for dev-placeholders feature..."
if grep -r "dev-placeholders" "$PROJECT_ROOT/crates/*/Cargo.toml" | grep -v "^#"; then
    echo "⚠️  INFO: dev-placeholders feature exists"
    echo "   Ensure this is NOT enabled in production builds"
fi

# Check for production build guards
echo ""
echo "📋 Checking for production build guards..."
GUARDS=$(grep -r "cfg(all(not(debug_assertions), not(test)))" "$PROJECT_ROOT/crates" --include="*.rs" | wc -l)
echo "ℹ️  Found $GUARDS production build guard(s)"

# Summary
echo ""
echo "========================================"
echo "📊 SUMMARY"
echo "========================================"
echo "❌ Critical Errors: $ERRORS"
echo "⚠️  Warnings: $WARNINGS"
echo ""

if [ $ERRORS -gt 0 ]; then
    echo "🔴 PRODUCTION READINESS: NOT READY"
    echo "   Critical issues must be fixed before launch"
    exit 1
elif [ $WARNINGS -gt 0 ]; then
    echo "🟡 PRODUCTION READINESS: CAUTION"
    echo "   Review warnings before launch"
    exit 0
else
    echo "🟢 PRODUCTION READINESS: READY"
    echo "   All critical checks passed"
    exit 0
fi
