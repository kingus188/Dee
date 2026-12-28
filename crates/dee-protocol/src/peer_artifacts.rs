use serde_json::Number;

contracts! {
    enum PeerArtifactStatus { Available = "available" }

    /// Explicitly selected result files, separate from transcript synchronization.
    pub struct PeerArtifact {
        id: String,
        task_id: String,
        device_id: String,
        name: String,
        mime_type: String,
        size: Number,
        sha256: String,
        created_at: String,
        status: PeerArtifactStatus,
    }

    pub struct PeerArtifactUpload {
        id: String,
        task_id: String,
        device_id: String,
        name: String,
        mime_type: String,
        size: Number,
        sha256: String,
        data: String,
    }
}
