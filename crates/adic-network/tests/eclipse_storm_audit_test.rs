//! AUDIT TEST: Eclipse & Storm Attacks (AUDIT_PLAN.md Section 6.1)
//!
//! Tests:
//! 1. Rate limiting enforces per-peer request limits
//! 2. Blacklisting protects against persistent attackers
//! 3. Circuit breaker opens after repeated failures
//! 4. Backpressure increases exponentially
//!
//! Risk: Network-level DoS via flooding or eclipse attacks

use std::time::Duration;

use adic_network::{
    resilience::{NetworkResilience, ResilienceConfig},
    security::SecurityManager,
};
use libp2p::{identity, PeerId};

/// AUDIT TEST: Rate limiting - prevents "storm" attacks
///
/// Per AUDIT_PLAN.md Section 6.1:
/// - A malicious peer sending excessive traffic should be rate limited
#[tokio::test]
async fn audit_rate_limiting_prevents_storm() {
    let security = SecurityManager::new();
    let keypair = identity::Keypair::generate_ed25519();
    let peer_id = PeerId::from(keypair.public());

    // First 100 requests should succeed (default limit)
    let mut success_count = 0;
    for _ in 0..100 {
        if security.check_rate_limit(&peer_id).await {
            success_count += 1;
        }
    }

    assert_eq!(
        success_count, 100,
        "First 100 requests should succeed under rate limit"
    );

    // 101st request should be rate limited
    let limited = !security.check_rate_limit(&peer_id).await;
    assert!(
        limited,
        "AUDIT FAIL: Rate limit not enforced after 100 requests"
    );

    println!("✓ Rate limiting prevents storm attacks");
}

/// AUDIT TEST: Blacklisting - persistent attacker is blocked
///
/// Per AUDIT_PLAN.md Section 6.1:
/// - Malicious peers can be blacklisted
/// - Blacklisted peers are immediately rejected
#[tokio::test]
async fn audit_blacklisting_blocks_attacker() {
    let security = SecurityManager::new();
    let keypair = identity::Keypair::generate_ed25519();
    let attacker_id = PeerId::from(keypair.public());

    // Before blacklisting - peer is allowed
    assert!(
        !security.is_blacklisted(&attacker_id).await,
        "New peer should not be blacklisted"
    );
    assert!(
        security.check_rate_limit(&attacker_id).await,
        "Non-blacklisted peer should pass rate limit"
    );

    // Blacklist the attacker
    security
        .blacklist_peer(attacker_id, "Detected malicious behavior")
        .await;

    // After blacklisting - peer is blocked
    assert!(
        security.is_blacklisted(&attacker_id).await,
        "AUDIT FAIL: Blacklisted peer should be blocked"
    );

    println!("✓ Blacklisting effectively blocks attackers");
}

/// AUDIT TEST: Circuit breaker - opens after repeated failures
///
/// Per AUDIT_PLAN.md Section 6.1:
/// - Unreliable peers trigger circuit breaker
/// - Circuit breaker prevents connection attempts
#[tokio::test]
async fn audit_circuit_breaker_opens_on_failures() {
    let config = ResilienceConfig {
        circuit_breaker_threshold: 3,
        circuit_breaker_timeout: Duration::from_secs(60),
        backoff_base: Duration::from_secs(1),
        backoff_max: Duration::from_secs(300),
        health_check_interval: Duration::from_secs(30),
    };

    let resilience = NetworkResilience::new(config);
    let peer = PeerId::random();

    // Initially can connect
    assert!(
        resilience.can_connect(&peer).await,
        "Should be able to connect to new peer"
    );

    // Record failures up to threshold
    for i in 0..3 {
        resilience.record_failure(&peer).await;
        println!("Recorded failure {} for peer", i + 1);
    }

    // After 3 failures, circuit should be open
    let can_connect = resilience.can_connect(&peer).await;
    assert!(
        !can_connect,
        "AUDIT FAIL: Circuit breaker should be open after {} failures",
        3
    );

    println!("✓ Circuit breaker opens after threshold failures");
}

/// AUDIT TEST: Circuit breaker recovery - half-open after timeout
///
/// After timeout, circuit moves to half-open state allowing one test connection
#[tokio::test]
async fn audit_circuit_breaker_recovery() {
    let config = ResilienceConfig {
        circuit_breaker_threshold: 2,
        circuit_breaker_timeout: Duration::from_millis(100), // Short timeout for test
        backoff_base: Duration::from_secs(1),
        backoff_max: Duration::from_secs(300),
        health_check_interval: Duration::from_secs(30),
    };

    let resilience = NetworkResilience::new(config);
    let peer = PeerId::random();

    // Open the circuit
    resilience.record_failure(&peer).await;
    resilience.record_failure(&peer).await;

    assert!(
        !resilience.can_connect(&peer).await,
        "Circuit should be open"
    );

    // Wait for timeout
    tokio::time::sleep(Duration::from_millis(150)).await;

    // Should be able to try again (half-open)
    assert!(
        resilience.can_connect(&peer).await,
        "Circuit should be half-open after timeout"
    );

    // Success should close the circuit
    resilience.record_success(&peer).await;

    // More requests should succeed
    assert!(
        resilience.can_connect(&peer).await,
        "Circuit should be closed"
    );

    println!("✓ Circuit breaker recovery works correctly");
}

/// AUDIT TEST: Exponential backoff - delays increase with failures
///
/// Per AUDIT_PLAN.md Section 6.1:
/// - Backoff should increase exponentially
/// - This prevents rapid reconnection attempts to failing peers
#[tokio::test]
async fn audit_exponential_backoff() {
    let config = ResilienceConfig {
        circuit_breaker_threshold: 10, // High threshold to not trigger circuit
        circuit_breaker_timeout: Duration::from_secs(60),
        backoff_base: Duration::from_secs(1),
        backoff_max: Duration::from_secs(300),
        health_check_interval: Duration::from_secs(30),
    };

    let backoff_max = config.backoff_max;
    let resilience = NetworkResilience::new(config);
    let peer = PeerId::random();

    // First backoff: 1s * 2^1 = 2s
    let backoff1 = resilience.calculate_backoff(&peer).await;
    // Second backoff: 1s * 2^2 = 4s
    let backoff2 = resilience.calculate_backoff(&peer).await;
    // Third backoff: 1s * 2^3 = 8s
    let backoff3 = resilience.calculate_backoff(&peer).await;

    println!("Backoff 1: {:?}", backoff1);
    println!("Backoff 2: {:?}", backoff2);
    println!("Backoff 3: {:?}", backoff3);

    assert!(
        backoff2 > backoff1,
        "AUDIT FAIL: Backoff should increase (1: {:?}, 2: {:?})",
        backoff1,
        backoff2
    );
    assert!(
        backoff3 > backoff2,
        "AUDIT FAIL: Backoff should continue increasing (2: {:?}, 3: {:?})",
        backoff2,
        backoff3
    );

    // Verify max cap is respected
    let mut backoff = backoff3;
    for _ in 0..20 {
        backoff = resilience.calculate_backoff(&peer).await;
    }

    assert!(
        backoff <= backoff_max,
        "AUDIT FAIL: Backoff exceeds max: {:?} > {:?}",
        backoff,
        backoff_max
    );

    println!("✓ Exponential backoff with cap works correctly");
}

/// AUDIT TEST: Backoff reset on success
#[tokio::test]
async fn audit_backoff_reset() {
    let resilience = NetworkResilience::new(ResilienceConfig::default());
    let peer = PeerId::random();

    // Increase backoff
    let backoff1 = resilience.calculate_backoff(&peer).await;
    let backoff2 = resilience.calculate_backoff(&peer).await;
    assert!(backoff2 > backoff1);

    // Reset
    resilience.reset_backoff(&peer).await;

    // Should be back to initial
    let backoff3 = resilience.calculate_backoff(&peer).await;
    assert_eq!(backoff3, backoff1, "Backoff should reset to initial value");

    println!("✓ Backoff reset works correctly");
}

/// AUDIT TEST: Multiple peers isolated - one attacker doesn't affect others
///
/// Per AUDIT_PLAN.md Section 6.1:
/// - Traffic isolation: one peer's abuse should not affect others
#[tokio::test]
async fn audit_peer_isolation() {
    let security = SecurityManager::new();

    let attacker_kp = identity::Keypair::generate_ed25519();
    let attacker_id = PeerId::from(attacker_kp.public());

    let honest_kp = identity::Keypair::generate_ed25519();
    let honest_id = PeerId::from(honest_kp.public());

    // Attacker exhausts rate limit
    for _ in 0..100 {
        security.check_rate_limit(&attacker_id).await;
    }
    // Attacker is now rate limited
    assert!(!security.check_rate_limit(&attacker_id).await);

    // Blacklist attacker
    security
        .blacklist_peer(attacker_id, "Excessive requests")
        .await;
    assert!(security.is_blacklisted(&attacker_id).await);

    // Honest peer should NOT be affected
    assert!(
        !security.is_blacklisted(&honest_id).await,
        "AUDIT FAIL: Honest peer should not be blacklisted"
    );
    assert!(
        security.check_rate_limit(&honest_id).await,
        "AUDIT FAIL: Honest peer should not be rate limited"
    );

    println!("✓ Peer isolation: attacker doesn't affect honest peers");
}

/// AUDIT TEST: Puzzle challenge for DoS mitigation
///
/// Per AUDIT_PLAN.md Section 6.1:
/// - Proof-of-work puzzles can throttle aggressive peers
#[tokio::test]
async fn audit_puzzle_challenge_dos_mitigation() {
    let security = SecurityManager::new();
    let peer_kp = identity::Keypair::generate_ed25519();
    let peer_id = PeerId::from(peer_kp.public());

    // Create puzzle challenge with difficulty 2 (low for testing)
    let challenge = security.create_puzzle_challenge(&peer_id, 2).await;

    assert!(!challenge.is_empty(), "Challenge should be generated");
    assert_eq!(
        challenge.len(),
        32,
        "Challenge should be 32 bytes (blake3 hash)"
    );

    // Invalid solution should fail
    let bad_solution = vec![0xFF; 32];
    let verified = security
        .verify_puzzle_solution(&peer_id, &bad_solution)
        .await;
    assert!(!verified, "Invalid puzzle solution should fail");

    println!("✓ Puzzle challenge mechanism works for DoS mitigation");
}

/// AUDIT TEST: Key exchange for secure channel establishment
#[tokio::test]
async fn audit_key_exchange_channel_security() {
    let security = SecurityManager::new();
    let peer_kp = identity::Keypair::generate_ed25519();
    let peer_id = PeerId::from(peer_kp.public());

    // Initialize key exchange
    let our_public = security.init_key_exchange(&peer_id).await;
    assert_eq!(our_public.len(), 32, "Public key should be 32 bytes");

    // Complete key exchange with simulated peer public key
    let peer_public = [0x42u8; 32]; // Simulated peer public key
    let result = security.complete_key_exchange(&peer_id, &peer_public).await;
    assert!(result.is_ok(), "Key exchange should complete");

    // After key exchange, encryption should work
    let plaintext = b"test message";
    let encrypted = security.encrypt_for_peer(&peer_id, plaintext).await;
    assert!(
        encrypted.is_ok(),
        "Encryption should succeed after key exchange"
    );

    println!("✓ Secure channel establishment works correctly");
}

/// AUDIT TEST: Network health monitoring
#[tokio::test]
async fn audit_network_health_monitoring() {
    let resilience = NetworkResilience::new(ResilienceConfig::default());

    // Create some peer states
    let peer1 = PeerId::random();
    let peer2 = PeerId::random();
    let peer3 = PeerId::random();

    // peer1 is healthy
    resilience.record_success(&peer1).await;

    // peer2 has failures but not tripped
    resilience.record_failure(&peer2).await;
    resilience.record_failure(&peer2).await;

    // peer3 trips the circuit
    for _ in 0..3 {
        resilience.record_failure(&peer3).await;
    }

    // Health check should not panic
    resilience.check_network_health().await;

    // Verify expected states
    assert!(
        resilience.can_connect(&peer1).await,
        "peer1 should be connectable"
    );
    assert!(
        resilience.can_connect(&peer2).await,
        "peer2 should be connectable (under threshold)"
    );
    assert!(
        !resilience.can_connect(&peer3).await,
        "peer3 should have open circuit"
    );

    println!("✓ Network health monitoring correctly tracks peer states");
}
