//! ML Inference Module for PoUW
//!
//! Provides ONNX Runtime-based ML model inference with:
//! - Resource limits (memory, compute time)
//! - Deterministic execution for reproducible results
//! - Support for common model formats (.onnx)
//!
//! # Feature Flag
//!
//! This module requires the `ml-inference` feature:
//! ```bash
//! cargo build -p adic-pouw --features ml-inference
//! ```
//!
//! # Example
//!
//! ```rust,ignore
//! use adic_pouw::ml::{OnnxExecutor, InferenceConfig, InferenceRequest};
//!
//! let config = InferenceConfig::default();
//! let executor = OnnxExecutor::new(config)?;
//!
//! let request = InferenceRequest {
//!     model_bytes: &model_data,
//!     input_data: &input_data,
//!     input_shape: vec![1, 28, 28, 1], // e.g., MNIST
//!     output_names: vec!["output".to_string()],
//! };
//!
//! let result = executor.run_inference(&request)?;
//! ```

#[cfg(feature = "ml-inference")]
mod onnx_executor;

#[cfg(feature = "ml-inference")]
pub use onnx_executor::*;

/// ML inference error types
#[derive(Debug, Clone)]
pub enum MLError {
    /// Model loading failed
    ModelLoadError(String),
    /// Invalid input data format
    InvalidInput(String),
    /// Inference execution failed
    ExecutionError(String),
    /// Resource limit exceeded
    ResourceLimitExceeded { resource: String, limit: String },
    /// Timeout during inference
    Timeout { limit_ms: u64, actual_ms: u64 },
}

impl std::fmt::Display for MLError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MLError::ModelLoadError(msg) => write!(f, "Model load error: {}", msg),
            MLError::InvalidInput(msg) => write!(f, "Invalid input: {}", msg),
            MLError::ExecutionError(msg) => write!(f, "Execution error: {}", msg),
            MLError::ResourceLimitExceeded { resource, limit } => {
                write!(
                    f,
                    "Resource limit exceeded: {} (limit: {})",
                    resource, limit
                )
            }
            MLError::Timeout {
                limit_ms,
                actual_ms,
            } => {
                write!(
                    f,
                    "Inference timeout: {}ms > {}ms limit",
                    actual_ms, limit_ms
                )
            }
        }
    }
}

impl std::error::Error for MLError {}
