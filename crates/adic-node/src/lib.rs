#![allow(clippy::needless_borrow)]
#![allow(clippy::unnecessary_cast)]
#![allow(clippy::collapsible_if)]
#![allow(clippy::clone_on_copy)]
#![allow(clippy::derivable_impls)]
#![allow(clippy::let_and_return)]
#![allow(clippy::needless_borrows_for_generic_args)]
#![allow(clippy::needless_range_loop)]
#![allow(clippy::redundant_closure)]
#![allow(clippy::should_implement_trait)]
#![allow(clippy::single_match)]
#![allow(clippy::too_many_arguments)]
#![allow(clippy::unwrap_or_default)]

pub mod api;
pub mod api_governance;
pub mod api_sse;
pub mod api_storage_market;
pub mod api_wallet;
pub mod api_wallet_tx;
pub mod api_ws;
pub mod auth;
pub mod auth_ed25519;
pub mod cert_authority;
pub mod cli;
pub mod cli_governance;
pub mod cli_storage_market;
pub mod config;
pub mod config_loader;
pub mod copyover;
pub mod economics_api;
pub mod events;
pub mod genesis;
pub mod genesis_keys;
pub mod logging;
pub mod metrics;
pub mod node;
pub mod openapi;
pub mod progress_display;
pub mod update_manager;
pub mod update_verifier;
pub mod wallet;
pub mod wallet_registry;

pub use config::NodeConfig;
pub use events::{EventBus, NodeEvent};
pub use metrics::Metrics;
pub use node::{AdicNode, NodeStats};

// Alias for test compatibility
pub type Node = AdicNode;
