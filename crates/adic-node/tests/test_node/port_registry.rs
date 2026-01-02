use std::sync::Mutex;

use std::{
    env,
    sync::OnceLock
};
struct PortRegistry {
    next_id: usize,
    base_port: u16,
    allocations: Vec<(usize, u16, u16)>, // (id, p2p_port, quic_port)
}

static PORT_REGISTRY: OnceLock<Mutex<PortRegistry>> = OnceLock::new();

/// Get or initialize the port registry
pub fn get_port_registry() -> &'static Mutex<PortRegistry> {
    PORT_REGISTRY.get_or_init(|| {
        let base = env::var("ADIC_TEST_PORT_MIN")
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(9000);
        
        Mutex::new(PortRegistry {
            next_id: 0,
            base_port: base,
            allocations: Vec::new(),
        })
    })
}

pub fn get_next_ports() -> (usize, u16, u16) {
    allocate_node_ports(1)[0]
}

/// Allocate ports for multiple nodes, returning (id, p2p_port, quic_port) tuples
pub fn allocate_node_ports(count: usize) -> Vec<(usize, u16, u16)> {
    let mut registry = get_port_registry().lock().unwrap();
    
    let mut results = Vec::with_capacity(count);
    
    for _ in 0..count {
        let id = registry.next_id;
        let port_offset = (id as u16) * 2;
        let p2p_port = registry.base_port + port_offset;
        let quic_port = registry.base_port + port_offset + 1;
        
        registry.allocations.push((id, p2p_port, quic_port));
        results.push((id, p2p_port, quic_port));
        
        registry.next_id += 1;
    }
    
    results
}

/// Look up ports by node ID
pub fn get_ports_by_id(id: usize) -> Option<(u16, u16)> {
    let registry = get_port_registry().lock().unwrap();
    registry.allocations
        .iter()
        .find(|(node_id, _, _)| *node_id == id)
        .map(|(_, p2p, quic)| (*p2p, *quic))
}

/// Get all current allocations
pub fn get_all_allocations() -> Vec<(usize, u16, u16)> {
    let registry = get_port_registry().lock().unwrap();
    registry.allocations.clone()
}