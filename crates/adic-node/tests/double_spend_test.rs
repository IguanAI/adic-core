use std::{time::Duration};
use tokio::{time::sleep};
mod test_utils;
use test_utils::node_factory::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 12)]
async fn test_create_nodes() {
    // let _ = tracing_subscriber::fmt().with_env_filter("adic_network=debug,test_create_nodes=info").try_init();
    let nodes = create_test_network(8).await.unwrap();
    let _ = transaction(&nodes[0], &nodes[1], 10).await;
    sleep(Duration::from_secs(2)).await;
    for node in nodes {
        let guard = node.lock().await;
        let message_count = guard.get_stats().await.unwrap().message_count;
        println!("{} has {} messages", guard.config.node.name, message_count)
    }
}
