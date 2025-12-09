//! Genesis Anchoring CLI Tool
//!
//! One-time tool to anchor ADIC genesis to Ethereum.
//!
//! # Usage
//!
//! ```bash
//! # Dry run (show calldata without submitting)
//! cargo run --example anchor_genesis --features ethereum-anchor -- --dry-run
//!
//! # Submit to Sepolia testnet
//! cargo run --example anchor_genesis --features ethereum-anchor -- \
//!     --rpc-url https://sepolia.infura.io/v3/YOUR_KEY \
//!     --private-key 0x... \
//!     --network sepolia
//!
//! # Submit to mainnet
//! cargo run --example anchor_genesis --features ethereum-anchor -- \
//!     --rpc-url https://mainnet.infura.io/v3/YOUR_KEY \
//!     --private-key 0x... \
//!     --network mainnet
//! ```

use std::env;

// Import from adic-finality
use adic_finality::l1_anchor::{
    genesis_anchor::mainnet as genesis_mainnet, GENESIS_ANCHOR_ADDRESS,
};
#[cfg(feature = "ethereum-anchor")]
use adic_finality::l1_anchor::{EthereumAnchor, EthereumConfig};

fn print_usage() {
    eprintln!(
        r#"
ADIC Genesis Anchoring Tool

Usage: anchor_genesis [OPTIONS]

Options:
    --dry-run           Show calldata without submitting
    --rpc-url URL       Ethereum JSON-RPC endpoint
    --private-key KEY   Private key for signing (hex, with or without 0x prefix)
    --network NETWORK   Target network: mainnet, sepolia, localhost (default: sepolia)
    --max-gas GWEI      Maximum gas price in gwei (default: 50)
    --help              Show this help message

Examples:
    # Dry run - show what would be submitted
    anchor_genesis --dry-run

    # Submit to Sepolia
    anchor_genesis --rpc-url https://sepolia.infura.io/v3/KEY --private-key 0x... --network sepolia

    # Submit to mainnet
    anchor_genesis --rpc-url https://eth.llamarpc.com --private-key 0x... --network mainnet
"#
    );
}

fn parse_private_key(key: &str) -> Result<[u8; 32], String> {
    let hex = key.strip_prefix("0x").unwrap_or(key);
    let bytes = hex::decode(hex).map_err(|e| format!("Invalid private key hex: {}", e))?;
    if bytes.len() != 32 {
        return Err(format!("Private key must be 32 bytes, got {}", bytes.len()));
    }
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&bytes);
    Ok(arr)
}

fn main() {
    let args: Vec<String> = env::args().collect();

    let mut dry_run = false;
    let mut rpc_url: Option<String> = None;
    let mut private_key: Option<String> = None;
    let mut network = "sepolia".to_string();
    let mut max_gas_gwei: u64 = 50;

    // Parse arguments
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--dry-run" => dry_run = true,
            "--help" | "-h" => {
                print_usage();
                return;
            }
            "--rpc-url" => {
                i += 1;
                if i < args.len() {
                    rpc_url = Some(args[i].clone());
                }
            }
            "--private-key" => {
                i += 1;
                if i < args.len() {
                    private_key = Some(args[i].clone());
                }
            }
            "--network" => {
                i += 1;
                if i < args.len() {
                    network = args[i].clone();
                }
            }
            "--max-gas" => {
                i += 1;
                if i < args.len() {
                    max_gas_gwei = args[i].parse().unwrap_or(50);
                }
            }
            _ => {
                eprintln!("Unknown argument: {}", args[i]);
                print_usage();
                std::process::exit(1);
            }
        }
        i += 1;
    }

    // Create genesis anchor data
    let genesis_data = match genesis_mainnet::genesis_anchor_data() {
        Ok(data) => data,
        Err(e) => {
            eprintln!("Failed to create genesis anchor data: {}", e);
            std::process::exit(1);
        }
    };

    // Show anchor data info
    println!("\n=== ADIC Genesis Anchor ===\n");
    println!("Genesis Hash:     {}", genesis_data.genesis_hash_hex());
    println!("Chain ID Hash:    {}", genesis_data.chain_id_hash_hex());
    println!(
        "Timestamp:        {} (2025-01-01T00:00:00Z)",
        genesis_data.timestamp
    );
    println!(
        "Total Supply:     {} ADIC",
        genesis_data.total_supply_adic()
    );
    println!("Target Address:   {}", GENESIS_ANCHOR_ADDRESS);
    println!();

    // Encode calldata
    let calldata = genesis_data.to_calldata();
    println!("Calldata ({} bytes):", calldata.len());
    println!("0x{}", hex::encode(&calldata));
    println!();

    // Estimate gas
    let estimated_gas: u64 = 21_000 + (calldata.len() as u64 * 16);
    println!("Estimated gas:    {} gas", estimated_gas);
    println!(
        "At {} gwei:       {} ETH",
        max_gas_gwei,
        (estimated_gas * max_gas_gwei) as f64 / 1_000_000_000.0
    );
    println!();

    if dry_run {
        println!("=== DRY RUN - No transaction submitted ===");
        println!("\nTo submit, run without --dry-run and provide:");
        println!("  --rpc-url <ETHEREUM_RPC_URL>");
        println!("  --private-key <PRIVATE_KEY_HEX>");
        println!("  --network <mainnet|sepolia|localhost>");
        return;
    }

    // Validate required parameters for submission
    let rpc_url = match rpc_url {
        Some(url) => url,
        None => {
            eprintln!("Error: --rpc-url is required for submission");
            print_usage();
            std::process::exit(1);
        }
    };

    let private_key = match private_key {
        Some(key) => match parse_private_key(&key) {
            Ok(k) => k,
            Err(e) => {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        },
        None => {
            eprintln!("Error: --private-key is required for submission");
            print_usage();
            std::process::exit(1);
        }
    };

    // Submit transaction
    #[cfg(feature = "ethereum-anchor")]
    {
        use tokio::runtime::Runtime;

        let rt = Runtime::new().expect("Failed to create runtime");
        rt.block_on(async {
            // Create config based on network
            let config = match network.as_str() {
                "mainnet" => EthereumConfig::mainnet(&rpc_url),
                "sepolia" => EthereumConfig::sepolia(&rpc_url),
                "localhost" => EthereumConfig::default(),
                _ => {
                    eprintln!(
                        "Unknown network: {}. Use mainnet, sepolia, or localhost",
                        network
                    );
                    std::process::exit(1);
                }
            };

            let config = EthereumConfig {
                max_gas_price_gwei: max_gas_gwei,
                ..config
            };

            println!("Connecting to {} ({})...", network, rpc_url);

            let anchor = match EthereumAnchor::new(config).await {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("Failed to connect: {}", e);
                    std::process::exit(1);
                }
            };

            println!("Submitting genesis anchor transaction...");

            let result = match anchor.anchor_genesis(&genesis_data, &private_key).await {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("Failed to submit transaction: {}", e);
                    std::process::exit(1);
                }
            };

            println!("\n=== Transaction Submitted ===");
            println!("TX Hash: {}", result.tx_hash);

            let explorer_url = match network.as_str() {
                "mainnet" => format!("https://etherscan.io/tx/{}", result.tx_hash),
                "sepolia" => format!("https://sepolia.etherscan.io/tx/{}", result.tx_hash),
                _ => format!("Transaction: {}", result.tx_hash),
            };
            println!("Explorer: {}", explorer_url);

            println!("\nWaiting for confirmation (this may take a few minutes)...");

            match anchor.wait_for_confirmation(&result.tx_hash, 300).await {
                Ok(confirmed) => {
                    if confirmed.status == adic_finality::l1_anchor::AnchorTxStatus::Confirmed {
                        println!("\n=== GENESIS ANCHOR CONFIRMED ===");
                        println!("Block Number:  {:?}", confirmed.block_number);
                        println!("Gas Used:      {:?}", confirmed.gas_used);
                        if let Some(cost) = confirmed.total_cost_wei {
                            println!("Total Cost:    {} ETH", cost as f64 / 1e18);
                        }
                        println!("\n*** IMPORTANT ***");
                        println!("Save this transaction hash for documentation:");
                        println!("{}", result.tx_hash);
                    } else {
                        eprintln!("\nTransaction failed on chain!");
                        std::process::exit(1);
                    }
                }
                Err(e) => {
                    eprintln!("\nFailed to confirm transaction: {}", e);
                    eprintln!("Check the explorer for status: {}", explorer_url);
                    std::process::exit(1);
                }
            }
        });
    }

    #[cfg(not(feature = "ethereum-anchor"))]
    {
        eprintln!("\nError: ethereum-anchor feature not enabled");
        eprintln!("Run with: cargo run --example anchor_genesis --features ethereum-anchor");
        std::process::exit(1);
    }
}
