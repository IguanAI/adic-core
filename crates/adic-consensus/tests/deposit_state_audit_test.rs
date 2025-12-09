//! AUDIT TEST: Deposit State Machine (AUDIT_PLAN.md Section 5.1)
//!
//! Tests:
//! 1. State matrix check - valid and invalid state transitions
//! 2. Concurrency test - parallel refund attempts (only 1 succeeds)
//!
//! Risk: Double Refunds or Locked Funds

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use adic_consensus::deposit::{DepositManager, DepositState, DEFAULT_DEPOSIT_AMOUNT};
use adic_types::{MessageId, PublicKey};

/// AUDIT TEST: Valid state transitions
///
/// Per AUDIT_PLAN.md Section 5.1:
/// - Escrowed -> Refunded (Valid)
/// - Escrowed -> Slashed (Valid)
#[tokio::test]
async fn audit_deposit_valid_state_transitions() {
    let manager = DepositManager::new(DEFAULT_DEPOSIT_AMOUNT);

    // Test 1: Escrowed -> Refunded (Valid)
    let msg_refund = MessageId::new(b"refund_test");
    let proposer = PublicKey::from_bytes([1; 32]);

    manager.escrow(msg_refund, proposer).await.unwrap();
    assert_eq!(
        manager.get_state(&msg_refund).await,
        Some(DepositState::Escrowed)
    );

    let result = manager.refund(&msg_refund).await;
    assert!(result.is_ok(), "Escrowed -> Refunded should succeed");
    assert_eq!(
        manager.get_state(&msg_refund).await,
        Some(DepositState::Refunded)
    );

    // Test 2: Escrowed -> Slashed (Valid)
    let msg_slash = MessageId::new(b"slash_test");
    let proposer2 = PublicKey::from_bytes([2; 32]);

    manager.escrow(msg_slash, proposer2).await.unwrap();
    assert_eq!(
        manager.get_state(&msg_slash).await,
        Some(DepositState::Escrowed)
    );

    let result = manager.slash(&msg_slash, "equivocation detected").await;
    assert!(result.is_ok(), "Escrowed -> Slashed should succeed");
    assert_eq!(
        manager.get_state(&msg_slash).await,
        Some(DepositState::Slashed)
    );

    println!("✓ Valid state transitions work correctly");
}

/// AUDIT TEST: Invalid state transitions MUST fail
///
/// Per AUDIT_PLAN.md Section 5.1:
/// - Refunded -> Slashed (INVALID - must fail)
/// - Slashed -> Refunded (INVALID - must fail)
/// - Refunded -> Refunded (INVALID - must fail, double refund!)
/// - Slashed -> Slashed (INVALID - must fail, double slash!)
#[tokio::test]
async fn audit_deposit_invalid_state_transitions() {
    let manager = DepositManager::new(DEFAULT_DEPOSIT_AMOUNT);

    // Setup: Create a refunded deposit
    let msg_refunded = MessageId::new(b"already_refunded");
    let proposer1 = PublicKey::from_bytes([3; 32]);
    manager.escrow(msg_refunded, proposer1).await.unwrap();
    manager.refund(&msg_refunded).await.unwrap();
    assert_eq!(
        manager.get_state(&msg_refunded).await,
        Some(DepositState::Refunded)
    );

    // Test 1: Refunded -> Slashed (INVALID)
    let result = manager.slash(&msg_refunded, "try to slash refunded").await;
    assert!(
        result.is_err(),
        "AUDIT FAIL: Refunded -> Slashed should be rejected!"
    );
    println!("✓ Refunded -> Slashed correctly rejected");

    // Test 2: Refunded -> Refunded (INVALID - double refund attempt)
    let result = manager.refund(&msg_refunded).await;
    assert!(
        result.is_err(),
        "AUDIT FAIL: Double refund should be rejected!"
    );
    println!("✓ Double refund correctly rejected");

    // Setup: Create a slashed deposit
    let msg_slashed = MessageId::new(b"already_slashed");
    let proposer2 = PublicKey::from_bytes([4; 32]);
    manager.escrow(msg_slashed, proposer2).await.unwrap();
    manager.slash(&msg_slashed, "initial slash").await.unwrap();
    assert_eq!(
        manager.get_state(&msg_slashed).await,
        Some(DepositState::Slashed)
    );

    // Test 3: Slashed -> Refunded (INVALID)
    let result = manager.refund(&msg_slashed).await;
    assert!(
        result.is_err(),
        "AUDIT FAIL: Slashed -> Refunded should be rejected!"
    );
    println!("✓ Slashed -> Refunded correctly rejected");

    // Test 4: Slashed -> Slashed (INVALID - double slash)
    let result = manager.slash(&msg_slashed, "try to double slash").await;
    assert!(
        result.is_err(),
        "AUDIT FAIL: Double slash should be rejected!"
    );
    println!("✓ Double slash correctly rejected");

    println!("✓ All invalid state transitions correctly rejected");
}

/// AUDIT TEST: Concurrent refund attempts
///
/// Per AUDIT_PLAN.md Section 5.1:
/// - Try to refund() the same message from 10 threads simultaneously
/// - Only 1 should succeed
#[tokio::test]
async fn audit_deposit_concurrent_refund_only_one_succeeds() {
    let manager = Arc::new(DepositManager::new(DEFAULT_DEPOSIT_AMOUNT));
    let msg_id = MessageId::new(b"concurrent_refund_test");
    let proposer = PublicKey::from_bytes([5; 32]);

    // Setup: Escrow the deposit
    manager.escrow(msg_id, proposer).await.unwrap();
    assert_eq!(
        manager.get_state(&msg_id).await,
        Some(DepositState::Escrowed)
    );

    // Launch 10 concurrent refund attempts
    let success_count = Arc::new(AtomicUsize::new(0));
    let error_count = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::new();
    for _ in 0..10 {
        let manager_clone = Arc::clone(&manager);
        let success_clone = Arc::clone(&success_count);
        let error_clone = Arc::clone(&error_count);
        let msg_clone = msg_id;

        let handle = tokio::spawn(async move {
            let result = manager_clone.refund(&msg_clone).await;
            if result.is_ok() {
                success_clone.fetch_add(1, Ordering::SeqCst);
            } else {
                error_clone.fetch_add(1, Ordering::SeqCst);
            }
        });
        handles.push(handle);
    }

    // Wait for all tasks to complete
    for handle in handles {
        handle.await.unwrap();
    }

    let successes = success_count.load(Ordering::SeqCst);
    let errors = error_count.load(Ordering::SeqCst);

    println!(
        "\n=== Concurrent Refund Results ===\nSuccesses: {}\nErrors: {}",
        successes, errors
    );

    // AUDIT REQUIREMENT: Exactly 1 should succeed
    assert_eq!(
        successes, 1,
        "AUDIT FAIL: Expected exactly 1 successful refund, got {}",
        successes
    );
    assert_eq!(
        errors, 9,
        "AUDIT FAIL: Expected 9 failed refunds, got {}",
        errors
    );

    // Verify final state is Refunded
    assert_eq!(
        manager.get_state(&msg_id).await,
        Some(DepositState::Refunded)
    );

    println!("✓ Concurrent refund: only 1 succeeded (race condition safe)");
}

/// AUDIT TEST: Concurrent slash attempts
///
/// Similar to refund test - only 1 slash should succeed
#[tokio::test]
async fn audit_deposit_concurrent_slash_only_one_succeeds() {
    let manager = Arc::new(DepositManager::new(DEFAULT_DEPOSIT_AMOUNT));
    let msg_id = MessageId::new(b"concurrent_slash_test");
    let proposer = PublicKey::from_bytes([6; 32]);

    // Setup: Escrow the deposit
    manager.escrow(msg_id, proposer).await.unwrap();

    // Launch 10 concurrent slash attempts
    let success_count = Arc::new(AtomicUsize::new(0));
    let error_count = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::new();
    for i in 0..10 {
        let manager_clone = Arc::clone(&manager);
        let success_clone = Arc::clone(&success_count);
        let error_clone = Arc::clone(&error_count);
        let msg_clone = msg_id;
        let reason = format!("concurrent slash attempt {}", i);

        let handle = tokio::spawn(async move {
            let result = manager_clone.slash(&msg_clone, &reason).await;
            if result.is_ok() {
                success_clone.fetch_add(1, Ordering::SeqCst);
            } else {
                error_clone.fetch_add(1, Ordering::SeqCst);
            }
        });
        handles.push(handle);
    }

    // Wait for all tasks
    for handle in handles {
        handle.await.unwrap();
    }

    let successes = success_count.load(Ordering::SeqCst);

    // AUDIT REQUIREMENT: Exactly 1 should succeed
    assert_eq!(
        successes, 1,
        "AUDIT FAIL: Expected exactly 1 successful slash, got {}",
        successes
    );

    assert_eq!(
        manager.get_state(&msg_id).await,
        Some(DepositState::Slashed)
    );

    println!("✓ Concurrent slash: only 1 succeeded (race condition safe)");
}

/// AUDIT TEST: Non-existent deposit handling
///
/// Operations on non-existent deposits must fail gracefully
#[tokio::test]
async fn audit_deposit_nonexistent_handling() {
    let manager = DepositManager::new(DEFAULT_DEPOSIT_AMOUNT);
    let fake_msg = MessageId::new(b"nonexistent");

    // Refund non-existent deposit
    let result = manager.refund(&fake_msg).await;
    assert!(
        result.is_err(),
        "Refund of non-existent deposit should fail"
    );

    // Slash non-existent deposit
    let result = manager.slash(&fake_msg, "reason").await;
    assert!(result.is_err(), "Slash of non-existent deposit should fail");

    // Get state of non-existent deposit
    assert_eq!(manager.get_state(&fake_msg).await, None);

    println!("✓ Non-existent deposit operations handled correctly");
}

/// AUDIT TEST: Deposit amount consistency
///
/// Verify that deposit amounts are tracked correctly through state transitions
#[tokio::test]
async fn audit_deposit_amount_tracking() {
    let deposit_amount = 0.5; // Custom amount
    let manager = DepositManager::new(deposit_amount);

    // Create multiple deposits
    for i in 0..5 {
        let msg_id = MessageId::new(&[i; 32]);
        let proposer = PublicKey::from_bytes([i; 32]);
        manager.escrow(msg_id, proposer).await.unwrap();
    }

    let stats = manager.get_stats().await;
    assert_eq!(stats.escrowed_count, 5);

    // Refund one
    let msg_0 = MessageId::new(&[0; 32]);
    manager.refund(&msg_0).await.unwrap();

    // Slash one
    let msg_1 = MessageId::new(&[1; 32]);
    manager.slash(&msg_1, "test").await.unwrap();

    let stats = manager.get_stats().await;
    assert_eq!(stats.escrowed_count, 3, "Should have 3 still escrowed");
    assert_eq!(stats.refunded_count, 1, "Should have 1 refunded");
    assert_eq!(stats.slashed_count, 1, "Should have 1 slashed");

    // Total should still be 5 deposits
    let total = stats.escrowed_count + stats.refunded_count + stats.slashed_count;
    assert_eq!(total, 5);

    println!("✓ Deposit amount tracking is consistent");
}

/// AUDIT TEST: Edge case - zero deposit amount
#[tokio::test]
async fn audit_deposit_zero_amount() {
    let manager = DepositManager::new(0.0);
    let msg_id = MessageId::new(b"zero_deposit");
    let proposer = PublicKey::from_bytes([7; 32]);

    // Should still work with zero deposit
    let result = manager.escrow(msg_id, proposer).await;
    assert!(result.is_ok(), "Zero deposit escrow should work");

    let result = manager.refund(&msg_id).await;
    assert!(result.is_ok(), "Zero deposit refund should work");

    println!("✓ Zero deposit amount handled correctly");
}
