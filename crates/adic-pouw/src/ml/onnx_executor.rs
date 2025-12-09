//! ONNX Runtime Executor for ML Inference
//!
//! Provides sandboxed ML model execution with resource limits.

use std::time::Instant;

use ndarray::{Array, IxDyn};
use ort::session::{builder::GraphOptimizationLevel, Session};
use tracing::{debug, info, warn};

use super::MLError;

/// Configuration for ONNX inference
#[derive(Debug, Clone)]
pub struct InferenceConfig {
    /// Maximum inference time in milliseconds
    pub max_inference_time_ms: u64,
    /// Maximum model size in bytes
    pub max_model_size_bytes: usize,
    /// Maximum input tensor size in bytes
    pub max_input_size_bytes: usize,
    /// Maximum output tensor size in bytes
    pub max_output_size_bytes: usize,
    /// Number of threads for inference (0 = auto)
    pub intra_op_num_threads: usize,
    /// Graph optimization level
    pub optimization_level: OptimizationLevel,
}

/// Optimization level for ONNX models
#[derive(Debug, Clone, Copy)]
pub enum OptimizationLevel {
    /// No optimization
    None,
    /// Basic optimizations
    Basic,
    /// Extended optimizations
    Extended,
    /// All optimizations
    All,
}

impl Default for InferenceConfig {
    fn default() -> Self {
        Self {
            max_inference_time_ms: 5_000,            // 5 seconds
            max_model_size_bytes: 100 * 1024 * 1024, // 100 MB
            max_input_size_bytes: 10 * 1024 * 1024,  // 10 MB
            max_output_size_bytes: 10 * 1024 * 1024, // 10 MB
            intra_op_num_threads: 1,                 // Single-threaded for determinism
            optimization_level: OptimizationLevel::Basic,
        }
    }
}

/// Request for ML inference
#[derive(Debug)]
pub struct InferenceRequest<'a> {
    /// Raw ONNX model bytes
    pub model_bytes: &'a [u8],
    /// Input tensor data (serialized as f32 values)
    pub input_data: &'a [u8],
    /// Shape of the input tensor
    pub input_shape: Vec<usize>,
    /// Name of the input in the model (if None, uses first input)
    pub input_name: Option<String>,
}

/// Result of ML inference
#[derive(Debug, Clone)]
pub struct InferenceResult {
    /// Output tensor data (serialized as bytes)
    pub output_data: Vec<u8>,
    /// Shape of the output tensor
    pub output_shape: Vec<usize>,
    /// Execution time in milliseconds
    pub execution_time_ms: u64,
    /// Hash of the output for verification
    pub output_hash: [u8; 32],
}

/// ONNX Runtime executor with resource limits
pub struct OnnxExecutor {
    config: InferenceConfig,
}

impl OnnxExecutor {
    /// Create a new ONNX executor with the given configuration
    pub fn new(config: InferenceConfig) -> Result<Self, MLError> {
        Ok(Self { config })
    }

    /// Run inference on the given model with input data
    pub fn run_inference(&self, request: &InferenceRequest) -> Result<InferenceResult, MLError> {
        let start = Instant::now();

        // Validate model size
        if request.model_bytes.len() > self.config.max_model_size_bytes {
            return Err(MLError::ResourceLimitExceeded {
                resource: "model_size".to_string(),
                limit: format!("{} bytes", self.config.max_model_size_bytes),
            });
        }

        // Validate input size
        if request.input_data.len() > self.config.max_input_size_bytes {
            return Err(MLError::ResourceLimitExceeded {
                resource: "input_size".to_string(),
                limit: format!("{} bytes", self.config.max_input_size_bytes),
            });
        }

        debug!(
            model_size = request.model_bytes.len(),
            input_size = request.input_data.len(),
            input_shape = ?request.input_shape,
            "Loading ONNX model for inference"
        );

        // Load the model
        let mut session = self.create_session(request.model_bytes)?;

        // Prepare input tensor
        let input_array = self.prepare_input_array(request)?;

        // Get input name (use provided or first input)
        let input_name = match &request.input_name {
            Some(name) => name.clone(),
            None => {
                let inputs: Vec<_> = session.inputs.iter().collect();
                if inputs.is_empty() {
                    return Err(MLError::InvalidInput("Model has no inputs".to_string()));
                }
                inputs[0].name.clone()
            }
        };

        // Check timeout before inference
        let elapsed_ms = start.elapsed().as_millis() as u64;
        if elapsed_ms > self.config.max_inference_time_ms {
            return Err(MLError::Timeout {
                limit_ms: self.config.max_inference_time_ms,
                actual_ms: elapsed_ms,
            });
        }

        // Create input tensor value
        let input_tensor = ort::value::Value::from_array(input_array)
            .map_err(|e| MLError::InvalidInput(format!("Failed to create ORT tensor: {}", e)))?;

        // Run inference using the session's run method
        let inference_start = Instant::now();
        let inputs = ort::inputs![&input_name => input_tensor];
        let outputs = session
            .run(inputs)
            .map_err(|e| MLError::ExecutionError(format!("Inference failed: {}", e)))?;

        let inference_time_ms = inference_start.elapsed().as_millis() as u64;

        // Check timeout after inference
        let total_elapsed_ms = start.elapsed().as_millis() as u64;
        if total_elapsed_ms > self.config.max_inference_time_ms {
            warn!(
                elapsed_ms = total_elapsed_ms,
                limit_ms = self.config.max_inference_time_ms,
                "Inference exceeded time limit"
            );
            return Err(MLError::Timeout {
                limit_ms: self.config.max_inference_time_ms,
                actual_ms: total_elapsed_ms,
            });
        }

        // Extract output
        let output_result = self.extract_output(&outputs)?;

        // Validate output size
        if output_result.0.len() > self.config.max_output_size_bytes {
            return Err(MLError::ResourceLimitExceeded {
                resource: "output_size".to_string(),
                limit: format!("{} bytes", self.config.max_output_size_bytes),
            });
        }

        // Compute output hash for verification
        let output_hash: [u8; 32] = blake3::hash(&output_result.0).into();

        info!(
            inference_time_ms = inference_time_ms,
            output_size = output_result.0.len(),
            output_shape = ?output_result.1,
            "Inference completed successfully"
        );

        Ok(InferenceResult {
            output_data: output_result.0,
            output_shape: output_result.1,
            execution_time_ms: inference_time_ms,
            output_hash,
        })
    }

    /// Create an ONNX session from model bytes
    fn create_session(&self, model_bytes: &[u8]) -> Result<Session, MLError> {
        let optimization_level = match self.config.optimization_level {
            OptimizationLevel::None => GraphOptimizationLevel::Disable,
            OptimizationLevel::Basic => GraphOptimizationLevel::Level1,
            OptimizationLevel::Extended => GraphOptimizationLevel::Level2,
            OptimizationLevel::All => GraphOptimizationLevel::Level3,
        };

        Session::builder()
            .map_err(|e| {
                MLError::ModelLoadError(format!("Failed to create session builder: {}", e))
            })?
            .with_optimization_level(optimization_level)
            .map_err(|e| {
                MLError::ModelLoadError(format!("Failed to set optimization level: {}", e))
            })?
            .with_intra_threads(self.config.intra_op_num_threads)
            .map_err(|e| MLError::ModelLoadError(format!("Failed to set thread count: {}", e)))?
            .commit_from_memory(model_bytes)
            .map_err(|e| MLError::ModelLoadError(format!("Failed to load model: {}", e)))
    }

    /// Prepare input as ndarray
    fn prepare_input_array(
        &self,
        request: &InferenceRequest,
    ) -> Result<ndarray::ArrayD<f32>, MLError> {
        // Calculate expected number of elements
        let expected_elements: usize = request.input_shape.iter().product();
        let expected_bytes = expected_elements * std::mem::size_of::<f32>();

        if request.input_data.len() != expected_bytes {
            return Err(MLError::InvalidInput(format!(
                "Input data size mismatch: expected {} bytes for shape {:?}, got {} bytes",
                expected_bytes,
                request.input_shape,
                request.input_data.len()
            )));
        }

        // Convert bytes to f32 array (little-endian)
        let floats: Vec<f32> = request
            .input_data
            .chunks_exact(4)
            .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
            .collect();

        // Create ndarray with the specified shape
        let shape = IxDyn(&request.input_shape);
        Array::from_shape_vec(shape, floats)
            .map_err(|e| MLError::InvalidInput(format!("Failed to create tensor: {}", e)))
    }

    /// Extract output tensor to bytes
    fn extract_output(
        &self,
        outputs: &ort::session::SessionOutputs,
    ) -> Result<(Vec<u8>, Vec<usize>), MLError> {
        // Get the first output
        let output_names: Vec<_> = outputs.iter().map(|(name, _)| name.clone()).collect();
        if output_names.is_empty() {
            return Err(MLError::ExecutionError("Model has no outputs".to_string()));
        }

        let output_tensor = outputs
            .get(&*output_names[0])
            .ok_or_else(|| MLError::ExecutionError("Failed to get output tensor".to_string()))?;

        // Try to extract tensor data
        let (shape_info, data): (&ort::tensor::Shape, &[f32]) =
            output_tensor.try_extract_tensor().map_err(|e| {
                MLError::ExecutionError(format!("Failed to extract output tensor: {}", e))
            })?;

        let shape: Vec<usize> = shape_info.iter().map(|&d| d as usize).collect();

        // Convert to bytes (little-endian f32)
        let bytes: Vec<u8> = data.iter().flat_map(|f| f.to_le_bytes()).collect();

        Ok((bytes, shape))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_inference_config_default() {
        let config = InferenceConfig::default();
        assert_eq!(config.max_inference_time_ms, 5_000);
        assert_eq!(config.intra_op_num_threads, 1);
    }

    #[test]
    fn test_create_executor() {
        let config = InferenceConfig::default();
        let executor = OnnxExecutor::new(config);
        assert!(executor.is_ok());
    }

    #[test]
    fn test_model_size_limit() {
        let config = InferenceConfig {
            max_model_size_bytes: 100,
            ..Default::default()
        };
        let executor = OnnxExecutor::new(config).unwrap();

        let request = InferenceRequest {
            model_bytes: &[0u8; 200], // Exceeds limit
            input_data: &[0u8; 4],
            input_shape: vec![1],
            input_name: None,
        };

        let result = executor.run_inference(&request);
        assert!(matches!(result, Err(MLError::ResourceLimitExceeded { .. })));
    }

    #[test]
    fn test_input_size_limit() {
        let config = InferenceConfig {
            max_input_size_bytes: 100,
            ..Default::default()
        };
        let executor = OnnxExecutor::new(config).unwrap();

        let request = InferenceRequest {
            model_bytes: &[0u8; 50],
            input_data: &[0u8; 200], // Exceeds limit
            input_shape: vec![50],
            input_name: None,
        };

        let result = executor.run_inference(&request);
        assert!(matches!(result, Err(MLError::ResourceLimitExceeded { .. })));
    }
}
