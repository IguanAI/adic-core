use std::{sync::Arc, time::Duration};
use tokio::{
    time::{sleep, timeout},
};
use tracing::{info, warn};
mod test_node;
use test_node::TestNode;


#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_three_node_finality() {
    // Initialize logging
    let _ = tracing_subscriber::fmt()
        .with_env_filter("adic_network=debug,three_node_finality_test=info")
        .try_init();

    info!("Starting 3-node finality test");

    // Get ports
    let [[tcp0, quic0], [tcp1, quic1], [tcp2, quic2]] = test_node::get_test_ports::<3>();
    // Create three nodes
    let node0 = Arc::new(TestNode::new(0, tcp0, quic0).await);
    let node1 = Arc::new(TestNode::new(1, tcp1, quic1).await);
    let node2 = Arc::new(TestNode::new(2, tcp2, quic2).await);

    // Start all nodes
    node0.start().await.expect("Failed to start node 0");
    node1.start().await.expect("Failed to start node 1");
    node2.start().await.expect("Failed to start node 2");

    // Give nodes time to initialize
    sleep(Duration::from_millis(500)).await;

    // Connect nodes in a ring: 0->1, 1->2, 2->0
    let quic1 = node1.actual_quic_port().await;
    match timeout(Duration::from_secs(5), node0.connect_to(quic1)).await {
        Ok(Ok(_)) => info!("Node 0 connected to Node 1"),
        Ok(Err(e)) => warn!("Node 0 failed to connect to Node 1: {}", e),
        Err(_) => warn!("Node 0 connection to Node 1 timed out"),
    }

    // Assert node0 eventually sees at least one connected peer
    {
        let mut ok = false;
        for _ in 0..10 {
            sleep(Duration::from_millis(200)).await;
            let peers = node0.network.read().await.get_connected_peers().await;
            if !peers.is_empty() {
                ok = true;
                break;
            }
        }
        assert!(
            ok,
            "Node 0 should report at least one connected peer (Node 1)"
        );
    }

    sleep(Duration::from_millis(500)).await;

    let quic2 = node2.actual_quic_port().await;
    match timeout(Duration::from_secs(5), node1.connect_to(quic2)).await {
        Ok(Ok(_)) => info!("Node 1 connected to Node 2"),
        Ok(Err(e)) => warn!("Node 1 failed to connect to Node 2: {}", e),
        Err(_) => warn!("Node 1 connection to Node 2 timed out"),
    }

    // Assert node1 eventually sees at least one connected peer
    {
        let mut ok = false;
        for _ in 0..10 {
            sleep(Duration::from_millis(200)).await;
            let peers = node1.network.read().await.get_connected_peers().await;
            if !peers.is_empty() {
                ok = true;
                break;
            }
        }
        assert!(
            ok,
            "Node 1 should report at least one connected peer (Node 2)"
        );
    }

    sleep(Duration::from_millis(500)).await;

    let quic0 = node0.actual_quic_port().await;
    match timeout(Duration::from_secs(5), node2.connect_to(quic0)).await {
        Ok(Ok(_)) => info!("Node 2 connected to Node 0"),
        Ok(Err(e)) => warn!("Node 2 failed to connect to Node 0: {}", e),
        Err(_) => warn!("Node 2 connection to Node 0 timed out"),
    }

    // Assert node2 eventually sees at least one connected peer
    {
        let mut ok = false;
        for _ in 0..10 {
            sleep(Duration::from_millis(200)).await;
            let peers = node2.network.read().await.get_connected_peers().await;
            if !peers.is_empty() {
                ok = true;
                break;
            }
        }
        assert!(
            ok,
            "Node 2 should report at least one connected peer (Node 0)"
        );
    }

    sleep(Duration::from_millis(500)).await;

    info!("Ring network topology established");

    // Submit genesis message from node 0 ONLY
    let genesis_id = node0
        .submit_message(b"Genesis".to_vec())
        .await
        .expect("Failed to submit genesis");
    info!(
        "Genesis message: {}",
        hex::encode(&genesis_id.as_bytes()[..8])
    );

    // Wait for genesis to propagate
    sleep(Duration::from_secs(2)).await;

    // After propagation, at least one other node should have stored a message
    {
        let (msg_count1, _, _) = node1.get_stats().await;
        let (msg_count2, _, _) = node2.get_stats().await;
        assert!(
            msg_count1 > 0 || msg_count2 > 0,
            "At least one peer should have received the genesis message"
        );
    }

    // Submit messages from each node to build the DAG
    let mut message_ids = vec![genesis_id];

    for round in 0..5 {
        info!("Round {}: Submitting messages", round);

        // Each node submits a message (but not another genesis)
        for (i, node) in [&node0, &node1, &node2].iter().enumerate() {
            // Skip the first message for nodes 1 and 2 in round 0 to avoid genesis conflicts
            if round == 0 && i > 0 {
                continue;
            }

            let content = format!("Round {} from Node {}", round, i);
            match node.submit_message(content.into_bytes()).await {
                Ok(msg_id) => {
                    message_ids.push(msg_id);
                    info!("Node {} submitted message in round {}", i, round);
                }
                Err(e) => {
                    warn!("Node {} failed to submit in round {}: {}", i, round, e);
                }
            }

            // Small delay between submissions
            sleep(Duration::from_millis(200)).await;
        }

        // Check finality after each round
        sleep(Duration::from_millis(500)).await;

        for (i, node) in [&node0, &node1, &node2].iter().enumerate() {
            let finalized = node.check_finality().await.unwrap_or_default();
            if !finalized.is_empty() {
                info!(
                    "Node {} has {} finalized messages after round {}",
                    i,
                    finalized.len(),
                    round
                );
            }
        }

        // Give time for propagation
        sleep(Duration::from_secs(1)).await;
    }

    info!("All messages submitted, checking final state");

    // Final finality check
    sleep(Duration::from_secs(2)).await;

    let mut total_finalized = 0;
    for (i, node) in [&node0, &node1, &node2].iter().enumerate() {
        let (msg_count, tip_count, finalized_count) = node.get_stats().await;
        info!(
            "Node {} final stats: {} messages, {} tips, {} finalized",
            i, msg_count, tip_count, finalized_count
        );
        total_finalized += finalized_count;
    }

    // Verify that at least some messages achieved finality
    assert!(
        total_finalized > 0,
        "No messages achieved finality across any node"
    );

    info!(
        "Test completed successfully! Total finalized messages: {}",
        total_finalized / 3
    );

    // Shutdown nodes
    for node in [&node0, &node1, &node2] {
        node.shutdown().await.ok();
    }
}
