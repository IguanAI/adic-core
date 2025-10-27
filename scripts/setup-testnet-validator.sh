#!/bin/bash
#
# ADIC Testnet Validator Node Setup Script
#
# Usage: curl -sSL https://raw.githubusercontent.com/IguanAI/adic-core/main/scripts/setup-testnet-validator.sh | bash
#
# This script will:
# - Stop any existing ADIC node
# - Request TLS certificate from bootstrap node
# - Build and configure the validator
# - Start the validator node
#

set -e

# Colors
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
NC='\033[0m'

# Configuration
ADIC_DIR="$HOME/adic"
DATA_DIR="$ADIC_DIR/data/testnet"
CERT_DIR="$ADIC_DIR/certs"
CONFIG_DIR="$ADIC_DIR/config"
LOG_FILE="$ADIC_DIR/setup.log"
PRIMARY_BOOTSTRAP="bootstrap1.adicl1.com"
CERT_SIGNING_PORT=8443

# Logging functions
log() {
    echo -e "${GREEN}[$(date +'%H:%M:%S')]${NC} $1" | tee -a "$LOG_FILE"
}

warn() {
    echo -e "${YELLOW}[WARN]${NC} $1" | tee -a "$LOG_FILE"
}

error() {
    echo -e "${RED}[ERROR]${NC} $1" | tee -a "$LOG_FILE"
    exit 1
}

section() {
    echo -e "\n${BLUE}========================================${NC}"
    echo -e "${BLUE}$1${NC}"
    echo -e "${BLUE}========================================${NC}\n"
}

# Check if running as root
check_root() {
    if [ "$EUID" -eq 0 ]; then
        error "Please do not run this script as root"
    fi
}

# Check for existing node process
check_existing_node() {
    section "Checking for Existing Node"

    if pgrep -x "adic" > /dev/null; then
        log "Found existing ADIC node process"
        log "Stopping existing node..."
        pkill -9 adic || true
        sleep 2

        if pgrep -x "adic" > /dev/null; then
            error "Failed to stop existing node. Please stop it manually and try again."
        fi

        log "✓ Existing node stopped"
    else
        log "No existing node found"
    fi
}

# Install dependencies
install_dependencies() {
    section "Installing Dependencies"

    log "Updating package list..."
    sudo apt-get update -qq

    log "Installing required packages..."
    sudo apt-get install -y -qq \
        build-essential \
        pkg-config \
        libssl-dev \
        curl \
        git \
        jq \
        openssl

    # Check for Rust
    if ! command -v cargo &> /dev/null; then
        log "Installing Rust..."
        curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
        source "$HOME/.cargo/env"
    else
        log "✓ Rust already installed: $(rustc --version)"
    fi

    log "✓ Dependencies installed"
}

# Create directory structure
setup_directories() {
    section "Setting Up Directories"

    mkdir -p "$ADIC_DIR"
    mkdir -p "$DATA_DIR"
    mkdir -p "$CERT_DIR"
    mkdir -p "$CONFIG_DIR"

    log "✓ Directories created"
}

# Check bootstrap connectivity
check_bootstrap() {
    section "Checking Bootstrap Connectivity"

    log "Testing connection to primary bootstrap..."

    if ! curl -s --connect-timeout 10 "http://$PRIMARY_BOOTSTRAP:8080/status" &>/dev/null; then
        warn "Cannot reach bootstrap at http://$PRIMARY_BOOTSTRAP:8080"
        warn "Trying https..."

        if ! curl -s --connect-timeout 10 "https://$PRIMARY_BOOTSTRAP:8080/status" &>/dev/null; then
            error "Cannot reach bootstrap node. Please check:\n  1. Bootstrap is running\n  2. Network connectivity\n  3. Firewall rules"
        fi
    fi

    log "✓ Bootstrap is reachable"
}

# Download CA certificate
download_ca_cert() {
    section "Downloading CA Certificate"

    cd "$CERT_DIR"

    log "Downloading CA certificate from bootstrap..."

    local max_retries=5
    local retry=0

    while [ $retry -lt $max_retries ]; do
        # Try insecure first (bootstrap might not have TLS yet)
        if curl -s --insecure -o ca.crt "https://$PRIMARY_BOOTSTRAP:$CERT_SIGNING_PORT/api/v1/ca-cert" 2>/dev/null ||
           curl -s -o ca.crt "http://$PRIMARY_BOOTSTRAP:8080/api/v1/ca-cert" 2>/dev/null; then

            if [ -s ca.crt ] && openssl x509 -in ca.crt -noout 2>/dev/null; then
                log "✓ CA certificate downloaded and validated"
                chmod 644 ca.crt
                return 0
            fi
        fi

        retry=$((retry + 1))
        warn "Download failed (attempt $retry/$max_retries)"

        if [ $retry -lt $max_retries ]; then
            log "Retrying in 5 seconds..."
            sleep 5
        fi
    done

    error "Failed to download CA certificate after $max_retries attempts"
}

# Generate node certificate
generate_node_cert() {
    section "Generating Node Certificate"

    cd "$CERT_DIR"

    local hostname=$(hostname -f 2>/dev/null || hostname)
    local ip=$(hostname -I | awk '{print $1}')

    log "Generating node private key..."
    openssl genrsa -out node.key 2048 2>/dev/null

    # Create OpenSSL config for SAN
    cat > openssl.cnf <<EOF
[req]
default_bits = 2048
distinguished_name = req_distinguished_name
req_extensions = v3_req
prompt = no

[req_distinguished_name]
C = US
ST = Testnet
L = ADIC
O = ADIC-DAG
OU = Validator Node
CN = $hostname

[v3_req]
keyUsage = critical, digitalSignature, keyEncipherment
extendedKeyUsage = serverAuth, clientAuth
subjectAltName = @alt_names

[alt_names]
DNS.1 = $hostname
DNS.2 = localhost
IP.1 = $ip
IP.2 = 127.0.0.1
EOF

    log "Generating certificate signing request..."
    openssl req -new -key node.key -out node.csr -config openssl.cnf 2>/dev/null

    chmod 600 node.key

    log "✓ Node key and CSR generated"
}

# Request signed certificate
request_signed_cert() {
    section "Requesting Signed Certificate"

    cd "$CERT_DIR"

    log "Sending CSR to bootstrap for signing..."

    local max_retries=5
    local retry=0

    while [ $retry -lt $max_retries ]; do
        # Try both endpoints
        if curl -s --insecure -X POST -F "csr=@node.csr" -o node.crt \
            "https://$PRIMARY_BOOTSTRAP:$CERT_SIGNING_PORT/api/v1/sign-csr" 2>/dev/null ||
           curl -s -X POST -F "csr=@node.csr" -o node.crt \
            "http://$PRIMARY_BOOTSTRAP:8080/api/v1/sign-csr" 2>/dev/null; then

            if [ -s node.crt ] && openssl x509 -in node.crt -noout 2>/dev/null; then
                log "✓ Certificate received and validated"
                chmod 644 node.crt
                return 0
            fi
        fi

        retry=$((retry + 1))
        warn "Certificate request failed (attempt $retry/$max_retries)"

        if [ $retry -lt $max_retries ]; then
            log "Retrying in 5 seconds..."
            sleep 5
        fi
    done

    error "Failed to obtain signed certificate after $max_retries attempts"
}

# Setup certificates
setup_certificates() {
    download_ca_cert
    generate_node_cert
    request_signed_cert
}

# Clone/update repository
setup_repository() {
    section "Setting Up Repository"

    local repo_dir="$HOME/github/adic/adic-core"

    if [ -d "$repo_dir" ]; then
        log "Repository already exists, updating..."
        cd "$repo_dir"
        git fetch origin
        git reset --hard origin/main
    else
        log "Cloning repository..."
        mkdir -p "$HOME/github/adic"
        cd "$HOME/github/adic"
        git clone https://github.com/IguanAI/adic-core.git
        cd adic-core
    fi

    log "✓ Repository ready at $repo_dir"
}

# Build node
build_node() {
    section "Building ADIC Node"

    local repo_dir="$HOME/github/adic/adic-core"
    cd "$repo_dir"

    log "Building in release mode (this may take several minutes)..."
    cargo build --release --bin adic 2>&1 | tee -a "$LOG_FILE" | grep -E "Compiling|Finished" || true

    if [ ! -f "target/release/adic" ]; then
        error "Build failed - binary not found"
    fi

    log "Copying binary to $ADIC_DIR..."
    cp target/release/adic "$ADIC_DIR/"

    log "✓ Node built successfully"
}

# Configure node
configure_node() {
    section "Configuring Node"

    local repo_dir="$HOME/github/adic/adic-core"

    # Copy config if it doesn't exist
    if [ ! -f "$CONFIG_DIR/testnet.toml" ]; then
        log "Copying testnet configuration..."
        cp "$repo_dir/config/testnet.toml" "$CONFIG_DIR/"
    fi

    # Update certificate paths in config
    log "Updating certificate paths in configuration..."
    sed -i "s|ca_cert_path = \".*\"|ca_cert_path = \"$CERT_DIR/ca.crt\"|" "$CONFIG_DIR/testnet.toml"
    sed -i "s|node_cert_path = \".*\"|node_cert_path = \"$CERT_DIR/node.crt\"|" "$CONFIG_DIR/testnet.toml"
    sed -i "s|node_key_path = \".*\"|node_key_path = \"$CERT_DIR/node.key\"|" "$CONFIG_DIR/testnet.toml"

    # Ensure use_production_tls is true
    sed -i "s|use_production_tls = false|use_production_tls = true|" "$CONFIG_DIR/testnet.toml"

    # Clear bootstrap_peers (use DNS seeds)
    sed -i "s|bootstrap_peers = \[.*\]|bootstrap_peers = []|" "$CONFIG_DIR/testnet.toml"

    log "✓ Configuration updated"
}

# Copy genesis file
setup_genesis() {
    section "Setting Up Genesis"

    local repo_dir="$HOME/github/adic/adic-core"

    if [ ! -f "$DATA_DIR/genesis.json" ]; then
        log "Copying genesis file..."
        if [ -f "$repo_dir/genesis.json" ]; then
            cp "$repo_dir/genesis.json" "$DATA_DIR/"
        else
            log "Downloading genesis from bootstrap..."
            curl -s "http://$PRIMARY_BOOTSTRAP:8080/genesis" -o "$DATA_DIR/genesis.json" || true
        fi
    else
        log "Genesis file already exists"
    fi
}

# Start node
start_node() {
    section "Starting Validator Node"

    cd "$ADIC_DIR"

    log "Starting node in background..."
    nohup ./adic start --network testnet > node.log 2>&1 &
    local pid=$!

    log "Node starting with PID: $pid"
    log "Waiting for node to initialize..."
    sleep 5

    if ps -p $pid > /dev/null; then
        log "✓ Node is running"
        log ""
        log "Logs: tail -f $ADIC_DIR/node.log"
        log "Status: curl http://localhost:8080/status"
    else
        error "Node failed to start. Check logs at $ADIC_DIR/node.log"
    fi
}

# Display summary
display_summary() {
    section "Setup Complete!"

    log "Validator node is now running and connected to testnet"
    log ""
    log "Useful commands:"
    log "  Check status:  curl http://localhost:8080/status | jq"
    log "  View logs:     tail -f $ADIC_DIR/node.log"
    log "  Check peers:   curl http://localhost:8080/peers | jq"
    log "  Stop node:     pkill adic"
    log "  Restart node:  cd $ADIC_DIR && ./adic start --network testnet"
    log ""
    log "Certificate information:"
    log "  CA cert:   $CERT_DIR/ca.crt"
    log "  Node cert: $CERT_DIR/node.crt"
    log "  Node key:  $CERT_DIR/node.key"
    log ""
    log "Join the community:"
    log "  Discord: https://discord.gg/adic"
    log "  Docs: https://docs.adicl1.com"
}

# Main execution
main() {
    echo -e "${GREEN}"
    echo "================================================"
    echo "   ADIC Testnet Validator Node Setup"
    echo "================================================"
    echo -e "${NC}"

    mkdir -p "$(dirname "$LOG_FILE")"

    check_root
    check_existing_node
    check_bootstrap
    install_dependencies
    setup_directories
    setup_certificates
    setup_repository
    build_node
    configure_node
    setup_genesis
    start_node
    display_summary
}

# Run main function
main "$@"
