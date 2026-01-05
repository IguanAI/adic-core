//! Alternative factory for creating test network with genesis.json and wallet.json files

use std::{
    fs,
    path::PathBuf,
    sync::Arc,
    time::Duration,
    ops::Deref
};

use tempfile::TempDir;
use adic_node::{
    AdicNode, NodeConfig, api::{AxisValue, SubmitFeatures}, genesis::{GenesisConfig, GenesisManifest}, wallet::NodeWallet
};
use adic_crypto::Keypair;
use tokio::{ spawn, sync::Mutex, task::JoinSet, time::{Instant, sleep}};
use adic_types::{
    ValueTransfer,
    *,
};
use std::fmt::Write;
use chrono::Utc;
use crate::test_node::port_registry::{get_next_ports, get_ports_by_id};

pub struct TestNode(Arc<Mutex<AdicNode>>);

impl Deref for TestNode {
    type Target = Arc<Mutex<AdicNode>>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Clone for TestNode {
    fn clone(&self) -> Self {
        TestNode(self.0.clone())
    }
}

impl TestNode {
   pub async fn new(config: NodeConfig) -> Self {
    TestNode(Arc::new(Mutex::new(
        AdicNode::new(config)
        .await.unwrap()
    )))
   }

    pub async fn send(&self, to: &TestNode, amount: u64) {
        let from_node = self.lock().await;
        let to_node = to.lock().await;

        let sender = from_node.wallet_address();
        let recipient = to_node.wallet_address();
        let sender_nonce = from_node.economics.balances.get_nonce(sender).await.unwrap();

        let transfer_amount = amount * 1_000_000_000;
        let transfer = ValueTransfer::new(
            sender.as_bytes().to_vec(),
            recipient.as_bytes().to_vec(),
            transfer_amount,
            sender_nonce + 1,
        );
        assert!(transfer.is_valid());
        let message_content = b"Payment for services rendered";
        let _ = from_node
            .submit_message_with_transfer(message_content.to_vec(), Some(transfer))
            .await
            .unwrap();
    }

    async fn create_diverse_parents(&self, genesis_id: MessageId) {
        let node = self.lock().await;
        // Create messages with diverse features to satisfy diversity requirements
        // We need at least d+1 parents with diverse p-adic balls
        // Use powers of 3 to ensure maximum diversity in base 3
        let diverse_values = [
            (1, 2, 4),       // Different low values
            (3, 5, 7),       // Prime numbers
            (9, 10, 11),     // Powers and neighbors
            (27, 28, 29),    // 3^3 and neighbors
            (81, 82, 83),    // 3^4 and neighbors
            (100, 101, 102), // Different century
        ];

        for (i, (v0, v1, v2)) in diverse_values.iter().enumerate() {
            let features = Some(SubmitFeatures{
                axes: vec![
                    AxisValue{ axis: 0, value: *v0},
                    AxisValue{ axis: 1, value: *v1},
                    AxisValue{ axis: 2, value: *v2}
                ]
            });
            println!("Creating Parent {}", i);
            let _ = node.submit_message_with_parents(format!("Parent {}", i + 1).into_bytes(), vec![genesis_id], features).await.unwrap();
        }
    }

    async fn create_genesis(&self) {
        let node = self.lock().await;
        // Create genesis message with all-zero features as per spec
        let genesis_features = Some(SubmitFeatures{
            axes: vec![
                AxisValue{ axis: 0, value: 0},
                AxisValue{ axis: 1, value: 0},
                AxisValue{ axis: 2, value: 0}
            ]
        });
        let genesis_id = node.submit_message_with_parents(b"Genesis".to_vec(), vec![], genesis_features).await.unwrap();
        println!("Genesis created");
        drop(node);
        self.create_diverse_parents(genesis_id).await;
    }

    pub async fn balance(&self) {
        let node = self.lock().await;
        let address = node.wallet_address();
        node.economics.balances.get_balance(address).await.unwrap();
    }

    pub async fn connect(&self, to: &TestNode) {
        let current_node = self.lock().await;
        let target_node = to.lock().await;

        let node_id = current_node.config.node.name.clone();
        let target_id = target_node.config.node.name.clone();

        let target_quic_port = if let Some(network) = &target_node.network {
            network.read().await.local_quic_port().await.unwrap_or(target_node.config.network.quic_port)
        } else {
            target_node.config.network.quic_port
        };
        
        let target_addr = format!("127.0.0.1:{}", target_quic_port).parse()
            .map_err(|e| anyhow::anyhow!("Invalid address format for node {}: {}", target_id, e)).unwrap();
        
        // println!("Connecting node {} to node {} at {}", node_id, target_id, target_addr);
        
        if let Some(network) = &current_node.network {
            if let Err(e) = network.read().await.connect_peer(target_addr).await {
                println!("Warning: Failed to connect node {} to node {}: {}", node_id, target_id, e);
            } else {
                // println!("Successfully connected node {} to node {}", node_id, target_id);
            }
        }
                
    }

    pub async fn run_node(&self) {
        let guard = self.lock().await;
        let _ = guard.run_setup().await;
        let cloned = Arc::clone(&self);
        let _handle = spawn(async move {
            let mut running = true;
            while running {
                let guard = cloned.lock().await;
                let _ = guard.run_step().await;
                running = *guard.running.read().await;
            }
        });
    }
}

async fn create_genesis_alt(nodes: &Vec<TestNode>) {
    // Create genesis message with all-zero features as per spec
    let genesis_features = AdicFeatures::new(vec![
        AxisPhi::new(0, QpDigits::from_u64(0, 3, 10)),
        AxisPhi::new(1, QpDigits::from_u64(0, 3, 10)),
        AxisPhi::new(2, QpDigits::from_u64(0, 3, 10)),
    ]);

    let keypair = Keypair::generate();
    let mut genesis = AdicMessage::new(
        vec![], // No parents for genesis
        genesis_features,
        AdicMeta::new(Utc::now()),
        *keypair.public_key(),
        b"Genesis".to_vec(),
    );

    // Sign the message
    let signature = keypair.sign(&genesis.to_bytes());
    genesis.signature = signature;
    
    // Create messages with diverse features to satisfy diversity requirements
    // We need at least d+1 parents with diverse p-adic balls
    // Use powers of 3 to ensure maximum diversity in base 3
    let diverse_values = [
        (1, 2, 4),       // Different low values
        (3, 5, 7),       // Prime numbers
        (9, 10, 11),     // Powers and neighbors
        (27, 28, 29),    // 3^3 and neighbors
        (81, 82, 83),    // 3^4 and neighbors
        (100, 101, 102), // Different century
    ];

    let mut msgs = Vec::new();
    for (i, (v0, v1, v2)) in diverse_values.iter().enumerate() {
        let features = AdicFeatures::new(vec![
            AxisPhi::new(0, QpDigits::from_u64(*v0, 3, 10)),
            AxisPhi::new(1, QpDigits::from_u64(*v1, 3, 10)),
            AxisPhi::new(2, QpDigits::from_u64(*v2, 3, 10)),
        ]);

        let keypair = Keypair::generate();
        let mut msg = AdicMessage::new(
            vec![genesis.id], // Point back to genesis
            features,
            AdicMeta::new(Utc::now()),
            *keypair.public_key(),
            format!("Parent {}", i + 1).into_bytes(),
        );

        let signature = keypair.sign(&msg.to_bytes());
        msg.signature = signature;
        msgs.push(msg);
    }
    for node_lock in nodes {
        let node = node_lock.lock().await;
        // Store directly in the node's storage
        node.storage.store_message(&genesis).await.unwrap();
        for msg in msgs.iter() {
            // Store the message - storage automatically manages tips
            node.storage.store_message(&msg).await.unwrap();
        }
        node.sync_tips_from_storage().await.unwrap();
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2); 
    for &b in bytes {
        write!(&mut s, "{:02x}", b).expect("Unable to write");
    }
    s
}

pub fn create_config() -> NodeConfig {
    let (node_index, p2p_port, quic_port) = get_next_ports();
    let temp_dir = TempDir::new()
        .map_err(|e| anyhow::anyhow!("Failed to create temp directory for node {}: {}", node_index, e)).unwrap().keep();
    
    let mut config = NodeConfig::default();
    config.node.name = format!("test-node-{}", node_index);
    config.node.data_dir = temp_dir;
    config.node.validator = true;
    config.node.bootstrap = Some(false);
    config.storage.backend = "memory".to_string();
    config.network.p2p_port = p2p_port;
    config.network.quic_port = quic_port;
    config.network.enabled = true;
    config.network.use_production_tls = false;
    config.network.max_peers = 50;
    config.network.bootstrap_peers = vec![format!("127.0.0.1:{}", get_ports_by_id(0).unwrap().0)];
    config
}

pub fn bootstrap_config() -> NodeConfig {
    let mut bootstrap_config = create_config();
    
    let wallet = NodeWallet::create_and_save(
        bootstrap_config.node.data_dir.as_path(),
        bootstrap_config.node.name.as_str(),
        "testnet-insecure-password"
    ).unwrap();

    let hex = encode_hex(wallet.address().as_bytes());
    let mut custom_config = GenesisConfig {
        chain_id: "my-custom-network".to_string(), // Not "adic-dag-v1"
        ..Default::default()
    };
    custom_config.allocations[4].0 = hex;
    bootstrap_config.genesis = Some(custom_config);
    bootstrap_config.node.bootstrap = Some(true);
    bootstrap_config.network.bootstrap_peers = Vec::new(); // No bootstrap peers for the primary bootstrap
    bootstrap_config
}

pub fn create_genesis_json(config: GenesisConfig) -> PathBuf {
    let shared_temp_dir = TempDir::new()
        .map_err(|e| anyhow::anyhow!("Failed to create shared temp directory: {}", e)).unwrap().keep();
    let genesis_path = shared_temp_dir.join("genesis.json");
    let manifest = GenesisManifest {
        config: config.clone(),
        hash: config.calculate_hash(),
        version: "1.0.0".to_string(),
    };
    let genesis_json = serde_json::to_string_pretty(&manifest).unwrap();
    std::fs::write(&genesis_path, &genesis_json).unwrap();
    shared_temp_dir
}


pub async fn create_test_network(count: usize) -> Vec<TestNode> {
    if count == 0 {
        return Vec::new();
    }
    let start = Instant::now();
    let mut nodes = Vec::with_capacity(count);

    let boot_config = bootstrap_config();
    let shared_temp_dir = create_genesis_json(boot_config.clone().genesis.unwrap());
    fs::copy(&shared_temp_dir.join("genesis.json"), &boot_config.node.data_dir.join("genesis.json")).unwrap();

    let bootstrap_node = TestNode::new(boot_config).await;
    nodes.push(bootstrap_node);

    for _ in 1..count {
        let config = create_config();
        let _ = fs::copy(&shared_temp_dir.join("genesis.json"), &config.node.data_dir.join("genesis.json"));     
        let node = TestNode::new(config).await;
        nodes.push(node);
    }

    let mut set = JoinSet::new();
    println!("Starting network engines... - time elapsed: {}", start.elapsed().as_secs_f64());
    for node in nodes.iter() {
        let pointer = node.clone();
        set.spawn(async move { pointer.run_node().await });
    }
    set.join_all().await;

    println!("Establishing connections... - time elapsed: {}", start.elapsed().as_secs_f64());
    if count > 1 {
        for i in 0..count {
            let next_node = (i + 1) % count;
            nodes[i].connect(&nodes[next_node]).await;
        }
    }
    create_genesis_alt(&nodes).await;
    println!("Successfully created and started test network with {} nodes (1 bootstrap + {} regular - time elapsed: {})", count, count - 1, start.elapsed().as_secs_f64());
    println!("Created Genesis - time elapsed: {})", start.elapsed().as_secs_f64());

    nodes
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(flavor = "multi_thread", worker_threads = 12)]
    async fn test_create_nodes() {
        // let _ = tracing_subscriber::fmt().with_env_filter("adic_network=debug,test_create_nodes=info").try_init();
        let nodes = create_test_network(8).await;
        nodes[0].send(&nodes[1], 10).await;
        sleep(Duration::from_secs(2)).await;
        for node in nodes {
            let guard = node.lock().await;
            let message_count = guard.get_stats().await.unwrap().message_count;
            println!("{} has {} messages", guard.config.node.name, message_count)
        }
    }
}