use std::{
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result};
use axum::{
    body::Bytes,
    extract::Multipart,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use tracing::{debug, error, info, warn};

/// Certificate Authority for testnet
#[derive(Clone)]
pub struct CertificateAuthority {
    ca_cert_path: PathBuf,
    ca_key_path: PathBuf,
    enabled: bool,
}

#[derive(Serialize, Deserialize)]
pub struct CertSigningRequest {
    pub csr: String,
}

#[derive(Serialize, Deserialize)]
pub struct SignedCertificate {
    pub certificate: String,
}

impl CertificateAuthority {
    /// Create a new Certificate Authority instance
    pub fn new<P: AsRef<Path>>(cert_dir: P) -> Result<Self> {
        let cert_dir = cert_dir.as_ref();
        let ca_cert_path = cert_dir.join("ca.crt");
        let ca_key_path = cert_dir.join("ca.key");

        // Check if CA files exist
        let enabled = ca_cert_path.exists() && ca_key_path.exists();

        if enabled {
            info!(
                ca_cert = %ca_cert_path.display(),
                ca_key = %ca_key_path.display(),
                "Certificate Authority initialized"
            );
        } else {
            warn!(
                "Certificate Authority disabled - CA files not found at {}",
                cert_dir.display()
            );
        }

        Ok(Self {
            ca_cert_path,
            ca_key_path,
            enabled,
        })
    }

    /// Check if CA is enabled
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Get CA certificate content
    pub async fn get_ca_cert(&self) -> Result<Vec<u8>> {
        if !self.enabled {
            anyhow::bail!("Certificate Authority is not enabled");
        }

        tokio::fs::read(&self.ca_cert_path)
            .await
            .context("Failed to read CA certificate")
    }

    /// Sign a Certificate Signing Request (CSR)
    pub async fn sign_csr(&self, csr_pem: &str) -> Result<String> {
        if !self.enabled {
            anyhow::bail!("Certificate Authority is not enabled");
        }

        // Create temporary directory for CSR processing
        let temp_dir = tempfile::tempdir().context("Failed to create temp directory")?;
        let temp_path = temp_dir.path();

        // Write CSR to temp file
        let csr_path = temp_path.join("request.csr");
        tokio::fs::write(&csr_path, csr_pem)
            .await
            .context("Failed to write CSR to temp file")?;

        debug!(
            csr_path = %csr_path.display(),
            "Processing certificate signing request"
        );

        // Verify CSR is valid
        let csr_path_str = csr_path
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("CSR path contains invalid UTF-8"))?;
        let verify_output = Command::new("openssl")
            .args(["req", "-in", csr_path_str, "-noout", "-text"])
            .output()
            .context("Failed to verify CSR")?;

        if !verify_output.status.success() {
            let error_msg = String::from_utf8_lossy(&verify_output.stderr);
            error!(error = %error_msg, "Invalid CSR");
            anyhow::bail!("Invalid CSR: {}", error_msg);
        }

        debug!("CSR validation passed");

        // Sign the CSR
        let cert_path = temp_path.join("signed.crt");
        let serial_path = temp_path.join("ca.srl");

        // Copy serial file if it exists, otherwise it will be created
        if self.ca_cert_path.with_extension("srl").exists() {
            let _ = tokio::fs::copy(self.ca_cert_path.with_extension("srl"), &serial_path).await;
        }

        // Sign with copy_extensions to preserve all extensions from CSR (OpenSSL 3.0+)
        let ca_cert_str = self
            .ca_cert_path
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("CA cert path contains invalid UTF-8"))?;
        let ca_key_str = self
            .ca_key_path
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("CA key path contains invalid UTF-8"))?;
        let cert_path_str = cert_path
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("Cert path contains invalid UTF-8"))?;
        let sign_output = Command::new("openssl")
            .args([
                "x509",
                "-req",
                "-in",
                csr_path_str,
                "-CA",
                ca_cert_str,
                "-CAkey",
                ca_key_str,
                "-CAcreateserial",
                "-out",
                cert_path_str,
                "-days",
                "3650",
                "-sha256",
                "-copy_extensions",
                "copyall",
            ])
            .output()
            .context("Failed to sign CSR")?;

        if !sign_output.status.success() {
            let error_msg = String::from_utf8_lossy(&sign_output.stderr);
            error!(error = %error_msg, "Failed to sign CSR");
            anyhow::bail!("Failed to sign CSR: {}", error_msg);
        }

        // Update serial file back to CA directory
        if serial_path.exists() {
            let _ = tokio::fs::copy(&serial_path, self.ca_cert_path.with_extension("srl")).await;
        }

        // Read signed certificate
        let signed_cert = tokio::fs::read_to_string(&cert_path)
            .await
            .context("Failed to read signed certificate")?;

        info!("Successfully signed certificate");

        Ok(signed_cert)
    }

    /// Sign a CSR from raw bytes
    pub async fn sign_csr_bytes(&self, csr_bytes: &[u8]) -> Result<String> {
        let csr_pem = String::from_utf8(csr_bytes.to_vec()).context("Invalid UTF-8 in CSR")?;
        self.sign_csr(&csr_pem).await
    }
}

/// Axum handler to get CA certificate
pub async fn handle_get_ca_cert(
    axum::extract::State(ca): axum::extract::State<CertificateAuthority>,
) -> Response {
    match ca.get_ca_cert().await {
        Ok(cert_bytes) => (
            StatusCode::OK,
            [("Content-Type", "application/x-pem-file")],
            cert_bytes,
        )
            .into_response(),
        Err(e) => {
            error!(error = %e, "Failed to get CA certificate");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": "Failed to retrieve CA certificate",
                    "details": e.to_string()
                })),
            )
                .into_response()
        }
    }
}

/// Axum handler to sign CSR
pub async fn handle_sign_csr(
    axum::extract::State(ca): axum::extract::State<CertificateAuthority>,
    mut multipart: Multipart,
) -> Response {
    // Extract CSR from multipart form
    let mut csr_bytes: Option<Bytes> = None;

    while let Ok(Some(field)) = multipart.next_field().await {
        if field.name() == Some("csr") {
            match field.bytes().await {
                Ok(bytes) => {
                    csr_bytes = Some(bytes);
                    break;
                }
                Err(e) => {
                    error!(error = %e, "Failed to read CSR from multipart");
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({
                            "error": "Failed to read CSR",
                            "details": e.to_string()
                        })),
                    )
                        .into_response();
                }
            }
        }
    }

    let csr_bytes = match csr_bytes {
        Some(bytes) => bytes,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": "Missing 'csr' field in request"
                })),
            )
                .into_response();
        }
    };

    // Sign the CSR
    match ca.sign_csr_bytes(&csr_bytes).await {
        Ok(signed_cert) => (
            StatusCode::OK,
            [("Content-Type", "application/x-pem-file")],
            signed_cert,
        )
            .into_response(),
        Err(e) => {
            error!(error = %e, "Failed to sign CSR");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": "Failed to sign certificate",
                    "details": e.to_string()
                })),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_ca_initialization() {
        let temp_dir = tempfile::tempdir().unwrap();
        let ca = CertificateAuthority::new(temp_dir.path()).unwrap();
        assert!(!ca.is_enabled());
    }
}
