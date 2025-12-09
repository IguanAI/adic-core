use std::collections::{HashMap, HashSet};

use adic_math::ball_id;
use adic_types::{AdicMessage, MessageId, PublicKey};
use chrono::Utc;
use tracing::{debug, info};

use super::simplex::{SimplicialComplex, VertexId};

/// Weighting parameters for simplex construction per Yellow Paper Section 5.1
/// Weight formula: R(m)^α * (1 + age)^(-β) where age is in seconds
#[derive(Debug, Clone)]
pub struct SimplexWeightParams {
    /// Reputation exponent (α) - typically 1.0
    pub alpha: f64,
    /// Age decay exponent (β) - typically 1.0
    pub beta: f64,
}

/// Build a simplicial complex from ADIC messages based on p-adic ball membership
/// Messages that share a p-adic ball on an axis form simplices together
///
/// This implements the ADIC-DAG paper's construction where:
/// - d-simplices are formed by (d+1) messages sharing a p-adic ball
/// - Weight is based on the maximum timestamp among the vertices
#[derive(Debug)]
pub struct AdicComplexBuilder {
    /// Map from MessageId to vertex index in the complex
    message_to_vertex: HashMap<MessageId, VertexId>,
    /// Reverse map from vertex to MessageId
    vertex_to_message: HashMap<VertexId, MessageId>,
    /// Next available vertex ID
    next_vertex_id: VertexId,
}

impl AdicComplexBuilder {
    /// Create a new builder
    pub fn new() -> Self {
        Self {
            message_to_vertex: HashMap::new(),
            vertex_to_message: HashMap::new(),
            next_vertex_id: 0,
        }
    }

    /// Get or create a vertex ID for a message
    fn get_or_create_vertex(&mut self, msg_id: MessageId) -> VertexId {
        if let Some(&vertex_id) = self.message_to_vertex.get(&msg_id) {
            return vertex_id;
        }

        let vertex_id = self.next_vertex_id;
        self.next_vertex_id += 1;
        self.message_to_vertex.insert(msg_id, vertex_id);
        self.vertex_to_message.insert(vertex_id, msg_id);
        vertex_id
    }

    /// Build simplicial complex from approval hyperedges (Yellow Paper §5)
    ///
    /// Per the paper: For each message y in the future cone, create a hyperedge
    /// consisting of {candidate, parents(y) that are in the future cone}.
    /// This represents the DAG approval structure, not p-adic ball proximity.
    ///
    /// Arguments:
    /// - `candidate`: The candidate message for which we're checking finality
    /// - `future_cone`: All messages that descend from (approve) the candidate
    /// - `reputations`: Map of proposer public keys to reputation values
    /// - `weight_params`: Parameters for reputation/age weighting
    /// - `dimension`: Target simplex dimension (d)
    ///
    /// Returns a simplicial complex where each simplex represents an approval relationship.
    pub fn build_from_approval_structure(
        &mut self,
        candidate: &AdicMessage,
        future_cone: &[AdicMessage],
        reputations: &HashMap<PublicKey, f64>,
        weight_params: &SimplexWeightParams,
        dimension: usize,
    ) -> SimplicialComplex {
        let mut complex = SimplicialComplex::new();

        if future_cone.is_empty() {
            debug!("No future cone messages for approval-based complex");
            return complex;
        }

        debug!(
            candidate_id = %candidate.id,
            future_cone_size = future_cone.len(),
            dimension = dimension,
            "Building simplicial complex from approval hyperedges (Yellow Paper §5)"
        );

        let now = Utc::now();

        // Build set of all message IDs in the future cone for fast lookup
        let future_cone_ids: HashSet<MessageId> = future_cone.iter().map(|m| m.id).collect();

        // Also include the candidate itself
        let candidate_vertex = self.get_or_create_vertex(candidate.id);

        let mut simplices_created = 0;

        // For each message in the future cone, create a hyperedge based on its parents
        for msg in future_cone {
            // Collect parents that are also in the future cone or are the candidate
            let mut approval_vertices: Vec<VertexId> = vec![candidate_vertex];
            let mut max_weight = self.compute_weight(candidate, reputations, weight_params, now);

            // Add msg itself as a vertex
            let msg_vertex = self.get_or_create_vertex(msg.id);
            approval_vertices.push(msg_vertex);
            max_weight = max_weight.max(self.compute_weight(msg, reputations, weight_params, now));

            // Add parents that are in the future cone
            for parent_id in &msg.parents {
                if future_cone_ids.contains(parent_id) || *parent_id == candidate.id {
                    let parent_vertex = self.get_or_create_vertex(*parent_id);
                    if !approval_vertices.contains(&parent_vertex) {
                        approval_vertices.push(parent_vertex);

                        // Find the parent message for weight calculation
                        if let Some(parent_msg) = future_cone.iter().find(|m| m.id == *parent_id) {
                            max_weight = max_weight.max(self.compute_weight(
                                parent_msg,
                                reputations,
                                weight_params,
                                now,
                            ));
                        }
                    }
                }
            }

            // Only create simplex if we have enough vertices for the target dimension
            // A d-simplex needs d+1 vertices
            if approval_vertices.len() > dimension {
                // Create the d-simplex from the first d+1 vertices
                let simplex_vertices: Vec<VertexId> =
                    approval_vertices.into_iter().take(dimension + 1).collect();
                complex.add_simplex_with_faces(simplex_vertices, max_weight);
                simplices_created += 1;
            } else if approval_vertices.len() >= 2 {
                // Create a lower-dimensional simplex if we don't have enough for target dimension
                // This helps build up the complex structure
                complex.add_simplex_with_faces(approval_vertices, max_weight);
                simplices_created += 1;
            }
        }

        // Sort by filtration order
        complex.sort_by_filtration();

        info!(
            candidate_id = %candidate.id,
            future_cone_size = future_cone.len(),
            simplices_created = simplices_created,
            total_simplices = complex.num_simplices(),
            "🔷 Built ADIC complex from approval hyperedges (Yellow Paper §5)"
        );

        complex
    }

    /// Compute weight for a message per Yellow Paper Section 5.1
    /// Weight formula: R(m)^α * (1 + age)^(-β)
    fn compute_weight(
        &self,
        msg: &AdicMessage,
        reputations: &HashMap<PublicKey, f64>,
        params: &SimplexWeightParams,
        now: chrono::DateTime<Utc>,
    ) -> f64 {
        let reputation = reputations.get(&msg.proposer_pk).copied().unwrap_or(1.0);
        let age_seconds = (now - msg.meta.timestamp).num_seconds().max(0) as f64;
        reputation.powf(params.alpha) * (1.0 + age_seconds).powf(-params.beta)
    }

    /// Build a simplicial complex from messages using p-adic ball membership
    ///
    /// Algorithm:
    /// 1. For each axis and radius, compute ball IDs for all messages
    /// 2. Group messages by ball ID
    /// 3. For each group with k messages, create C(k, d+1) d-simplices
    /// 4. Weight each simplex by the maximum timestamp of its vertices
    pub fn build_from_messages(
        &mut self,
        messages: &[AdicMessage],
        axis: u32,
        radius: usize,
        dimension: usize,
    ) -> SimplicialComplex {
        let mut complex = SimplicialComplex::new();

        if messages.is_empty() {
            debug!("No messages provided for complex construction");
            return complex;
        }

        debug!(
            num_messages = messages.len(),
            axis = axis,
            radius = radius,
            target_dimension = dimension,
            "Building ADIC simplicial complex from messages"
        );

        // Group messages by their ball ID on the given axis
        let mut ball_to_messages: HashMap<Vec<u8>, Vec<(MessageId, f64)>> = HashMap::new();

        for msg in messages {
            // Find the axis features
            if let Some(axis_phi) = msg.features.phi.iter().find(|phi| phi.axis.0 == axis) {
                // Compute ball ID
                let ball = ball_id(&axis_phi.qp_digits, radius);

                // Get timestamp as weight
                let weight = msg.meta.timestamp.timestamp() as f64;

                ball_to_messages
                    .entry(ball)
                    .or_default()
                    .push((msg.id, weight));
            }
        }

        let num_balls = ball_to_messages.len();
        let mut balls_with_simplices = 0;

        // For each ball with enough messages, create simplices
        for (_ball_id, msg_list) in ball_to_messages {
            if msg_list.len() < dimension + 1 {
                continue; // Not enough messages to form a d-simplex
            }

            balls_with_simplices += 1;

            // Create all d-simplices from the messages in this ball
            // For dimension d, we need d+1 vertices
            self.create_simplices_from_ball(&mut complex, &msg_list, dimension);
        }

        // Sort by filtration order
        complex.sort_by_filtration();

        info!(
            num_messages = messages.len(),
            num_balls = num_balls,
            balls_with_d_simplices = balls_with_simplices,
            total_simplices = complex.num_simplices(),
            "🔷 Built ADIC complex via p-adic ball membership"
        );

        complex
    }

    /// Build a simplicial complex with reputation/age weighting per Yellow Paper Section 5.1
    ///
    /// Weight formula: R(m)^α * (1 + age)^(-β)
    /// where R(m) is the message proposer's reputation and age is in seconds
    ///
    /// This is the spec-compliant weighting for weighted persistent homology.
    pub fn build_with_reputation_weights(
        &mut self,
        messages: &[AdicMessage],
        reputations: &HashMap<PublicKey, f64>,
        weight_params: &SimplexWeightParams,
        axis: u32,
        radius: usize,
        dimension: usize,
    ) -> SimplicialComplex {
        let mut complex = SimplicialComplex::new();

        if messages.is_empty() {
            debug!("No messages provided for complex construction");
            return complex;
        }

        let now = Utc::now();

        debug!(
            num_messages = messages.len(),
            axis = axis,
            radius = radius,
            target_dimension = dimension,
            alpha = weight_params.alpha,
            beta = weight_params.beta,
            "Building ADIC simplicial complex with reputation/age weighting"
        );

        // Group messages by their ball ID on the given axis
        let mut ball_to_messages: HashMap<Vec<u8>, Vec<(MessageId, f64)>> = HashMap::new();

        for msg in messages {
            // Find the axis features
            if let Some(axis_phi) = msg.features.phi.iter().find(|phi| phi.axis.0 == axis) {
                // Compute ball ID
                let ball = ball_id(&axis_phi.qp_digits, radius);

                // Compute reputation/age weight per paper formula:
                // weight = R(m)^α * (1 + age)^(-β)
                let reputation = reputations.get(&msg.proposer_pk).copied().unwrap_or(1.0);
                let age_seconds = (now - msg.meta.timestamp).num_seconds().max(0) as f64;

                let weight = reputation.powf(weight_params.alpha)
                    * (1.0 + age_seconds).powf(-weight_params.beta);

                ball_to_messages
                    .entry(ball)
                    .or_default()
                    .push((msg.id, weight));
            }
        }

        let num_balls = ball_to_messages.len();
        let mut balls_with_simplices = 0;

        // For each ball with enough messages, create simplices
        for (_ball_id, msg_list) in ball_to_messages {
            if msg_list.len() < dimension + 1 {
                continue; // Not enough messages to form a d-simplex
            }

            balls_with_simplices += 1;

            // Create all d-simplices from the messages in this ball
            self.create_simplices_from_ball(&mut complex, &msg_list, dimension);
        }

        // Sort by filtration order
        complex.sort_by_filtration();

        info!(
            num_messages = messages.len(),
            num_balls = num_balls,
            balls_with_d_simplices = balls_with_simplices,
            total_simplices = complex.num_simplices(),
            "🔷 Built ADIC complex with reputation/age weighting"
        );

        complex
    }

    /// Build a simplicial complex from messages checking proximity across ALL specified axes
    ///
    /// Per Yellow Paper Definition 5.1, the simplicial complex must be built across all d axes.
    /// Messages must share a p-adic ball on EVERY axis to form simplices together.
    ///
    /// Algorithm:
    /// 1. For each message, compute ball IDs on all specified axes
    /// 2. Group messages by composite ball ID (tuple of ball IDs across all axes)
    /// 3. For each group with k messages, create C(k, d+1) d-simplices
    pub fn build_from_messages_multi_axis(
        &mut self,
        messages: &[AdicMessage],
        axes: &[u32],
        rho: &[u32],
        radius: usize,
        dimension: usize,
    ) -> SimplicialComplex {
        let mut complex = SimplicialComplex::new();

        if messages.is_empty() || axes.is_empty() {
            debug!("No messages or axes provided for multi-axis complex construction");
            return complex;
        }

        debug!(
            num_messages = messages.len(),
            num_axes = axes.len(),
            radius = radius,
            target_dimension = dimension,
            "Building ADIC simplicial complex with multi-axis ball membership"
        );

        // Group messages by composite ball ID (must match on ALL axes)
        let mut ball_to_messages: HashMap<Vec<Vec<u8>>, Vec<(MessageId, f64)>> = HashMap::new();

        for msg in messages {
            // Compute ball ID on each axis
            let mut composite_ball = Vec::new();
            let mut has_all_axes = true;

            for &axis in axes {
                if let Some(axis_phi) = msg.features.phi.iter().find(|phi| phi.axis.0 == axis) {
                    // Use rho[axis] as the effective radius for this axis
                    let effective_radius =
                        rho.get(axis as usize).copied().unwrap_or(radius as u32) as usize;
                    let ball = ball_id(&axis_phi.qp_digits, effective_radius);
                    composite_ball.push(ball);
                } else {
                    has_all_axes = false;
                    break;
                }
            }

            if has_all_axes {
                let weight = msg.meta.timestamp.timestamp() as f64;
                ball_to_messages
                    .entry(composite_ball)
                    .or_default()
                    .push((msg.id, weight));
            }
        }

        let num_composite_balls = ball_to_messages.len();
        let mut balls_with_simplices = 0;

        // For each composite ball with enough messages, create simplices
        for (_composite_ball_id, msg_list) in ball_to_messages {
            if msg_list.len() < dimension + 1 {
                continue;
            }

            balls_with_simplices += 1;
            self.create_simplices_from_ball(&mut complex, &msg_list, dimension);
        }

        complex.sort_by_filtration();

        info!(
            num_messages = messages.len(),
            num_axes = axes.len(),
            num_composite_balls = num_composite_balls,
            balls_with_d_simplices = balls_with_simplices,
            total_simplices = complex.num_simplices(),
            "🔷 Built ADIC complex via multi-axis p-adic ball membership"
        );

        complex
    }

    /// Build a simplicial complex with reputation/age weighting across ALL specified axes
    ///
    /// Per Yellow Paper Section 5.1, uses weight formula: R(m)^α * (1 + age)^(-β)
    /// Messages must share a p-adic ball on EVERY axis to form simplices.
    #[allow(clippy::too_many_arguments)]
    pub fn build_with_reputation_weights_multi_axis(
        &mut self,
        messages: &[AdicMessage],
        reputations: &HashMap<PublicKey, f64>,
        weight_params: &SimplexWeightParams,
        axes: &[u32],
        rho: &[u32],
        radius: usize,
        dimension: usize,
    ) -> SimplicialComplex {
        let mut complex = SimplicialComplex::new();

        if messages.is_empty() || axes.is_empty() {
            debug!("No messages or axes provided for multi-axis complex construction");
            return complex;
        }

        let now = Utc::now();

        debug!(
            num_messages = messages.len(),
            num_axes = axes.len(),
            radius = radius,
            target_dimension = dimension,
            alpha = weight_params.alpha,
            beta = weight_params.beta,
            "Building ADIC simplicial complex with multi-axis reputation/age weighting"
        );

        // Group messages by composite ball ID (must match on ALL axes)
        let mut ball_to_messages: HashMap<Vec<Vec<u8>>, Vec<(MessageId, f64)>> = HashMap::new();

        for msg in messages {
            let mut composite_ball = Vec::new();
            let mut has_all_axes = true;

            for &axis in axes {
                if let Some(axis_phi) = msg.features.phi.iter().find(|phi| phi.axis.0 == axis) {
                    let effective_radius =
                        rho.get(axis as usize).copied().unwrap_or(radius as u32) as usize;
                    let ball = ball_id(&axis_phi.qp_digits, effective_radius);
                    composite_ball.push(ball);
                } else {
                    has_all_axes = false;
                    break;
                }
            }

            if has_all_axes {
                // Compute reputation/age weight per paper formula
                let reputation = reputations.get(&msg.proposer_pk).copied().unwrap_or(1.0);
                let age_seconds = (now - msg.meta.timestamp).num_seconds().max(0) as f64;
                let weight = reputation.powf(weight_params.alpha)
                    * (1.0 + age_seconds).powf(-weight_params.beta);

                ball_to_messages
                    .entry(composite_ball)
                    .or_default()
                    .push((msg.id, weight));
            }
        }

        let num_composite_balls = ball_to_messages.len();
        let mut balls_with_simplices = 0;

        for (_composite_ball_id, msg_list) in ball_to_messages {
            if msg_list.len() < dimension + 1 {
                continue;
            }

            balls_with_simplices += 1;
            self.create_simplices_from_ball(&mut complex, &msg_list, dimension);
        }

        complex.sort_by_filtration();

        info!(
            num_messages = messages.len(),
            num_axes = axes.len(),
            num_composite_balls = num_composite_balls,
            balls_with_d_simplices = balls_with_simplices,
            total_simplices = complex.num_simplices(),
            "🔷 Built ADIC complex with multi-axis reputation/age weighting"
        );

        complex
    }

    /// Create all d-simplices from messages in the same ball
    fn create_simplices_from_ball(
        &mut self,
        complex: &mut SimplicialComplex,
        messages: &[(MessageId, f64)],
        dimension: usize,
    ) {
        let n = messages.len();
        let d = dimension;

        // We need d+1 vertices for a d-simplex
        if n < d + 1 {
            return;
        }

        // Generate all combinations of (d+1) messages
        let mut indices: Vec<usize> = (0..=d).collect();

        loop {
            // Create a simplex from current combination
            let mut vertices = Vec::new();
            let mut max_weight = 0.0f64;

            for &idx in &indices {
                let (msg_id, weight) = messages[idx];
                let vertex_id = self.get_or_create_vertex(msg_id);
                vertices.push(vertex_id);
                max_weight = max_weight.max(weight);
            }

            // Add the simplex (and its faces automatically)
            complex.add_simplex_with_faces(vertices, max_weight);

            // Generate next combination
            if !next_combination(&mut indices, n) {
                break;
            }
        }
    }

    /// Get the MessageId for a vertex
    pub fn get_message_id(&self, vertex_id: VertexId) -> Option<MessageId> {
        self.vertex_to_message.get(&vertex_id).copied()
    }

    /// Get the vertex ID for a message
    pub fn get_vertex_id(&self, msg_id: &MessageId) -> Option<VertexId> {
        self.message_to_vertex.get(msg_id).copied()
    }
}

impl Default for AdicComplexBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Generate the next k-combination in lexicographic order
/// Returns false if we've exhausted all combinations
fn next_combination(indices: &mut [usize], n: usize) -> bool {
    let k = indices.len();
    if k == 0 || n == 0 {
        return false;
    }

    // Find the rightmost index that can be incremented
    let mut i = k;
    loop {
        if i == 0 {
            return false; // All combinations exhausted
        }
        i -= 1;

        if indices[i] < n - k + i {
            break;
        }
    }

    // Increment and propagate
    indices[i] += 1;
    for j in i + 1..k {
        indices[j] = indices[j - 1] + 1;
    }

    true
}

#[cfg(test)]
mod tests {
    use adic_crypto::Keypair;
    use adic_types::{AdicFeatures, AdicMeta, AxisPhi, QpDigits, DEFAULT_P, DEFAULT_PRECISION};
    use chrono::Utc;

    use super::*;

    fn create_test_message(vertices: Vec<u64>, keypair: &Keypair) -> AdicMessage {
        // Create features with axis 0 based on first vertex value
        let features = AdicFeatures::new(vec![AxisPhi::new(
            0,
            QpDigits::from_u64(vertices[0], DEFAULT_P, DEFAULT_PRECISION),
        )]);

        let meta = AdicMeta::new(Utc::now());

        let mut msg = AdicMessage::new(
            vec![],
            features,
            meta,
            *keypair.public_key(),
            format!("test_{:?}", vertices).into_bytes(),
        );

        let signature = keypair.sign(&msg.to_bytes());
        msg.signature = signature;

        msg
    }

    #[test]
    fn test_builder_vertex_mapping() {
        let mut builder = AdicComplexBuilder::new();
        let keypair = Keypair::generate();
        let msg1 = create_test_message(vec![1], &keypair);
        let msg2 = create_test_message(vec![2], &keypair);

        let v1 = builder.get_or_create_vertex(msg1.id);
        let v2 = builder.get_or_create_vertex(msg2.id);

        assert_ne!(v1, v2);
        assert_eq!(builder.get_vertex_id(&msg1.id), Some(v1));
        assert_eq!(builder.get_message_id(v1), Some(msg1.id));

        // Getting same message again should return same vertex
        let v1_again = builder.get_or_create_vertex(msg1.id);
        assert_eq!(v1, v1_again);
    }

    #[test]
    fn test_build_simple_complex() {
        let mut builder = AdicComplexBuilder::new();
        let keypair = Keypair::generate();

        // Create 4 messages with IDENTICAL p-adic values (guaranteed to be in same ball)
        // Using value 0 for all, they will definitely share ball at any radius
        let messages = vec![
            create_test_message(vec![0], &keypair),
            create_test_message(vec![0], &keypair),
            create_test_message(vec![0], &keypair),
            create_test_message(vec![0], &keypair),
        ];

        // For dimension 2, we need 3 vertices per simplex
        // With 4 messages in same ball, we should get C(4,3) = 4 triangles
        let complex = builder.build_from_messages(&messages, 0, 3, 2);

        // Should have created simplices (vertices + edges + triangles + faces)
        assert!(complex.num_simplices() > 0);
        eprintln!("Created {} simplices", complex.num_simplices());
    }

    #[test]
    fn test_next_combination() {
        let mut indices = vec![0, 1, 2];
        let n = 5;

        assert!(next_combination(&mut indices, n));
        assert_eq!(indices, vec![0, 1, 3]);

        assert!(next_combination(&mut indices, n));
        assert_eq!(indices, vec![0, 1, 4]);

        assert!(next_combination(&mut indices, n));
        assert_eq!(indices, vec![0, 2, 3]);
    }

    #[test]
    fn test_empty_messages() {
        let mut builder = AdicComplexBuilder::new();
        let messages: Vec<AdicMessage> = vec![];

        let complex = builder.build_from_messages(&messages, 0, 3, 2);
        assert_eq!(complex.num_simplices(), 0);
    }
}
