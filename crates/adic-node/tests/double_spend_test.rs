use std::{time::Duration};
use tokio::{time::sleep};
mod test_node;
use test_node::node_factory::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 12)]
async fn test_create_nodes() {
    // let _ = tracing_subscriber::fmt().with_env_filter("adic_network=debug,test_create_nodes=info").try_init();
    let nodes = create_test_network(20).await;
    let mut count = 0;
    for (i, node) in nodes.iter().enumerate() {
        let node_id = format!("node-{}", i);
        for j in 0..20 {
            println!("total count {}: sending transaction {} from {}", count, j, node_id);
            count += 1;

            let next_node = (i + 1) % nodes.len();
            node.send(&nodes[next_node], 10).await;
        }
    }

    sleep(Duration::from_secs(2)).await;
    for node in nodes {
        let guard = node.lock().await;
        let message_count = guard.get_stats().await.unwrap().message_count;
        println!("{} has {} messages", guard.config.node.name, message_count)
    }
}
