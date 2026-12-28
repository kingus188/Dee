use crate::schema::{Flag, Map, Nullable};
use serde_json::Number;

contracts! {
    @peer_artifacts::{PeerArtifact};

    pub enum DesktopAgentKind {
        Pi = "pi",
        Codex = "codex",
        Claude = "claude",
        Acp = "acp",
        Omp = "omp",
    }

    enum AgentCapabilitiesNativeResume {
        Supported = "supported",
        Unsupported = "unsupported",
        Unknown = "unknown",
    }

    enum AgentCapabilitiesApproval {
        ToolCallback = "tool-callback",
        ProviderRequest = "provider-request",
    }

    enum AgentCapabilitiesCancellation {
        RuntimeTask = "runtime-task",
        ProcessStop = "process-stop",
    }

    enum HistoryTransfer { TextOnly = "text-only" }

    pub struct AgentCapabilities {
        native_resume: AgentCapabilitiesNativeResume,
        approval: AgentCapabilitiesApproval,
        cancellation: AgentCapabilitiesCancellation,
        history_transfer: HistoryTransfer,
        rollback: Flag<false>,
    }

    enum HandoffOmission {
        Attachments = "attachments",
        ToolState = "tool-state",
        HiddenReasoning = "hidden-reasoning",
    }

    enum DesktopHandoffStatus { Pending = "pending", Submitted = "submitted" }

    pub struct DesktopHandoff {
        source: DesktopAgentKind,
        target: DesktopAgentKind,
        created_at: String,
        total_messages: Number,
        included_messages: Number,
        omitted_messages: Number,
        first_message_id?: String,
        last_message_id?: String,
        omitted: Vec<HandoffOmission>,
        status: DesktopHandoffStatus,
    }

    enum ReviewDecision { Accepted = "accepted", Rejected = "rejected" }

    pub struct DesktopRunReview {
        revision: Number,
        result_version: String,
        decision: ReviewDecision,
        reason?: String,
        reviewed_at: String,
    }

    pub struct DesktopRunReviewInput {
        session_id: String,
        request_id: String,
        result_version: String,
        expected_revision: Number,
        decision: ReviewDecision,
        reason?: String,
    }

    enum ExternalAgentKind { Codex = "codex", Claude = "claude", Acp = "acp", Omp = "omp" }

    enum DesktopAgentRunStatus {
        Running = "running",
        Succeeded = "succeeded",
        Failed = "failed",
        Cancelled = "cancelled",
        Interrupted = "interrupted",
        Unknown = "unknown",
    }

    enum DesktopAgentRunCancellation {
        NotRequested = "not_requested",
        Confirmed = "confirmed",
        Unknown = "unknown",
    }

    enum DesktopAgentRunReview {
        Unsupported = "unsupported",
        Pending = "pending",
        Accepted = "accepted",
        Rejected = "rejected",
    }

    /// Execution outcome and human review are independent.
    pub struct DesktopAgentRun {
        id: String,
        session_id: String,
        native_session_id?: String,
        agent: ExternalAgentKind,
        status: DesktopAgentRunStatus,
        request: String,
        result: Nullable<String>,
        cancellation: DesktopAgentRunCancellation,
        result_version?: String,
        review: DesktopAgentRunReview,
        review_revision?: Number,
        reviews?: Vec<DesktopRunReview>,
    }

    enum DesktopMessageRole { User = "user", Assistant = "assistant" }

    struct DesktopMessage {
        id: String,
        role: DesktopMessageRole,
        text: String,
    }

    pub struct DesktopConversation {
        session_id: String,
        agent: DesktopAgentKind,
        messages: Vec<DesktopMessage>,
    }

    pub struct DesktopConversationUpload {
        .. conversation: DesktopConversation,
        device_id: String,
        revision: Number,
    }

    enum ExternalAgentConfigAccess { Ask = "ask", Full = "full" }

    enum ExternalAgentConfigPermission {
        Default = "default",
        ReadOnly = "readOnly",
        AutoEdit = "autoEdit",
    }

    pub struct ExternalAgentConfig {
        executable: String,
        args: Vec<String>,
        access?: ExternalAgentConfigAccess,
        mode?: String,
        permission?: ExternalAgentConfigPermission,
        permission_mode?: String,
        sandbox?: String,
        approval_policy?: String,
        effort?: String,
        model?: String,
    }

    enum PermissionParameterName {
        PermissionMode = "permissionMode",
        Sandbox = "sandbox",
        ApprovalPolicy = "approvalPolicy",
    }

    pub struct AgentPermissionParameter {
        parameter: PermissionParameterName,
        values: Vec<String>,
    }

    pub enum DesktopPiEffort {
        Off = "off",
        Minimal = "minimal",
        Low = "low",
        Medium = "medium",
        High = "high",
        XHigh = "xhigh",
        Max = "max",
    }

    enum PiAccess { Ask = "ask", Full = "full" }

    struct PiModel {
        provider: String,
        model_id: String,
    }

    pub struct DesktopAgentSelection {
        kind: DesktopAgentKind,
        config?: ExternalAgentConfig,
        pi_access?: PiAccess,
        pi_model?: Nullable<PiModel>,
        pi_effort?: Nullable<DesktopPiEffort>,
    }

    pub struct AgentQuestion {
        id: String,
        text: String,
        options?: Vec<String>,
        secret?: bool,
    }

    pub struct AgentApproval {
        id: String,
        title: String,
        detail: String,
        questions?: Vec<AgentQuestion>,
    }

    pub struct AgentApprovalAnswer {
        id: String,
        allow: bool,
        answers?: Map<String>,
    }

    enum AgentActivityStatus { Running = "running", Done = "done", Failed = "failed" }

    pub struct AgentActivity {
        id: String,
        title: String,
        status: AgentActivityStatus,
        detail?: String,
    }

    pub struct AgentProgress {
        request_id: String,
        started_at: String,
        last_event_at?: String,
    }

    enum ExternalAgentStateStatus {
        Idle = "idle",
        Running = "running",
        Waiting = "waiting",
        Done = "done",
        Failed = "failed",
        Cancelled = "cancelled",
        Interrupted = "interrupted",
    }

    pub struct ExternalAgentState {
        /// Observed provider events, not a heartbeat or proof of liveness.
        progress?: AgentProgress,
        status: ExternalAgentStateStatus,
        session_id?: String,
        activities: Vec<AgentActivity>,
        approvals: Vec<AgentApproval>,
    }

    enum DesktopPeerJobStatus {
        Queued = "queued",
        Running = "running",
        Done = "done",
        Failed = "failed",
    }

    struct PeerSession {
        agent: DesktopAgentKind,
        session_id: String,
    }

    struct DesktopPeerJobCancellation {
        requested_at: String,
        confirmed_at?: String,
    }

    pub struct DesktopPeerJob {
        id: String,
        source: String,
        target: String,
        task: String,
        status: DesktopPeerJobStatus,
        result?: String,
        created_at: String,
        updated_at: String,
        source_session?: PeerSession,
        target_session?: PeerSession,
        delivery_error?: String,
        result_delivered?: bool,
        approved?: bool,
        workspace?: String,
        constraints?: String,
        acceptance_criteria?: String,
        cancellation?: DesktopPeerJobCancellation,
    }

    pub enum ConversationSyncMode { Local = "local", Summary = "summary", Full = "full" }

    enum ConversationSyncStateStatus {
        Local = "local",
        Pending = "pending",
        Synced = "synced",
    }

    pub struct ConversationSyncState {
        session_id: String,
        mode: ConversationSyncMode,
        summary: String,
        server_id?: String,
        server_mismatch?: bool,
        revision: Number,
        sent_revision: Number,
        previously_shared: bool,
        status: ConversationSyncStateStatus,
    }

    struct DesktopAgentSnapshotModel {
        api: String,
        base_url: String,
        model: String,
        context_window: Number,
        max_tokens: Number,
        has_api_key: bool,
    }

    enum DesktopAgentSnapshotCollaboration {
        Connecting = "connecting",
        Ready = "ready",
        Pairing = "pairing",
        Unavailable = "unavailable",
        Offline = "offline",
    }

    pub struct DesktopAgentSnapshot {
        peer_agent?: DesktopAgentKind,
        conversation_sync?: ConversationSyncState,
        runs?: Vec<DesktopAgentRun>,
        capabilities?: AgentCapabilities,
        handoff?: DesktopHandoff,
        pi_access?: PiAccess,
        pi_effort?: Nullable<DesktopPiEffort>,
        pi_model?: Nullable<PiModel>,
        agent?: DesktopAgentKind,
        agent_config?: ExternalAgentConfig,
        external?: ExternalAgentState,
        pi_configured?: bool,
        configured: bool,
        model: DesktopAgentSnapshotModel,
        knowledge_directory?: Nullable<String>,
        workspace: Nullable<String>,
        node_id: String,
        busy: bool,
        messages: Vec<DesktopMessage>,
        jobs: Vec<DesktopPeerJob>,
        server_connected: bool,
        error?: String,
        collaboration?: DesktopAgentSnapshotCollaboration,
    }

    pub struct DesktopAgentModel {
        id: String,
        name: String,
        efforts: Vec<String>,
    }

    pub struct DesktopSessionRequest {
        session_id: String,
    }

    pub struct DesktopSummaryDraft {
        summary: String,
        source_revision: String,
    }

    pub struct DesktopSyncRequest {
        session_id: String,
        mode: ConversationSyncMode,
        summary?: String,
        source_revision?: String,
    }

    pub struct DesktopSendRequest {
        id: String,
        text: String,
    }

    pub struct DesktopFileRequest {
        path: String,
    }

    pub struct DesktopPeerSession {
        .. session: PeerSession,
        status?: String,
    }

    pub struct DesktopPeerSessionRequest {
        node: String,
        session: PeerSession,
    }

    pub struct DesktopPeerRequest {
        id: String,
        source: String,
        target: String,
        task: String,
        source_session?: PeerSession,
        target_session?: PeerSession,
        workspace?: String,
        constraints?: String,
        acceptance_criteria?: String,
    }

    pub struct DesktopArtifact {
        .. artifact: PeerArtifact,
        download_url: String,
    }
}
