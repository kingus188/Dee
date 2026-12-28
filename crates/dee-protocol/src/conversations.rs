use crate::schema::{Map, Nullable, ReadonlyArray};
use serde_json::{Number, Value};

contracts! {
    @attachments::{AttachmentInput, AttachmentSummary};
    @tasks::{Reminder};
    @teams_conversations::{TeamsChatRecord};

    pub enum ConversationStatus {
        Active = "active",
        Waiting = "waiting",
        Completed = "completed",
    }

    pub struct ConversationItem {
        id: Number,
        title: String,
        created_at: String,
        archived_at?: Nullable<String>,
        status?: ConversationStatus,
        archiving_at?: Nullable<String>,
        channel?: String,
        fork_of?: Number,
        fork_at_entry?: Number,
    }

    pub struct ServerInfo {
        pid: Number,
        started_at: String,
        boots: Number,
        model: String,
        api: String,
        configured: bool,
    }

    pub struct ToolArgs {
        .. extra: Map<Value>,
        task?: String,
        seconds?: Number,
    }

    pub struct RunningTool {
        name: String,
        call_id?: String,
        args?: ToolArgs,
        status: String,
        output?: String,
        details?: Value,
    }

    struct ContentBlock {
        r#type: String,
        text?: String,
        thinking?: String,
        name?: String,
        arguments?: ToolArgs,
        args?: ToolArgs,
    }

    union MessageContent { Text(String), Blocks(Vec<ContentBlock>) }

    struct GenerationMessage {
        content: MessageContent,
    }

    struct Generation {
        text?: String,
        message?: GenerationMessage,
    }

    pub struct LiveView {
        text?: String,
        stream?: String,
        generation?: Generation,
        tools?: Vec<RunningTool>,
    }

    pub struct Usage {
        input?: Number,
        output?: Number,
        input_tokens?: Number,
        output_tokens?: Number,
        total_tokens?: Number,
        models?: Map<Usage>,
    }

    enum ViewEntryKind { User = "user", Assistant = "assistant", Tool = "tool" }

    struct ViewEntryTeams {
        records: Vec<TeamsChatRecord>,
    }

    struct ViewToolCall {
        id: String,
        name: String,
        args: ToolArgs,
    }

    pub struct ViewEntry {
        id: Number,
        kind: ViewEntryKind,
        text: String,
        /// Source message time in Unix milliseconds; absent when no valid time was recorded.
        timestamp?: Number,
        attachments?: Vec<AttachmentSummary>,
        /// Host-verified forwarded IM input; model instructions stay outside the display payload.
        teams?: ViewEntryTeams,
        tool_calls?: Vec<ViewToolCall>,
        error?: String,
        tool_call_id?: String,
        name?: String,
        is_error?: bool,
    }

    pub struct TaskView {
        id: Number,
        kind: String,
        status: String,
        phase: Nullable<String>,
        owner: Nullable<Number>,
        background: bool,
        conversation_id: Number,
        conversations: ReadonlyArray<Number>,
    }

    struct Todo {
        text: String,
        done: bool,
    }

    pub struct ConversationNotes {
        todos: Vec<Todo>,
        memos: Vec<String>,
    }

    /// todos 与 memos 合计最多 1000 条，每条最多 16000 字，总正文最多 128000 字。
    /// base 必填；保存事务中与当前笔记逐字段比较，不同返回 409，applied 幂等记录不变。
    pub struct NotesEditRequest {
        notes: ConversationNotes,
        base: ConversationNotes,
    }

    struct Subagent {
        conversation_id: Number,
        task: String,
        status: String,
    }

    pub struct ConversationView {
        conversation_id: Number,
        entries: Vec<ViewEntry>,
        live: LiveView,
        busy: bool,
        inbox: Number,
        read_only?: bool,
        status?: ConversationStatus,
        archived_at?: Nullable<String>,
        archiving_at?: Nullable<String>,
        /// Display source of this Dee conversation, not an external inbox or a send permission.
        channel?: String,
        notes: ConversationNotes,
        usage: Nullable<Usage>,
        tasks: Vec<TaskView>,
        reminders: Vec<Reminder>,
        subagents: Vec<Subagent>,
        parent_id: Nullable<Number>,
    }

    enum MessageRequestMode { Steer = "steer", FollowUp = "followUp" }

    pub struct MessageRequest {
        text?: String,
        request_id?: String,
        mode?: MessageRequestMode,
        attachments?: Vec<AttachmentInput>,
    }

    pub struct MessageResponse {
        submission_id: Number,
    }

    enum SubmissionStatus {
        Queued = "queued",
        Placed = "placed",
        Done = "done",
        Unanswered = "unanswered",
    }

    pub struct MessageStatus {
        .. response: MessageResponse,
        status: SubmissionStatus,
        entry_id?: Number,
    }

    pub struct ConversationSearchQuery {
        query: String,
        status?: ConversationStatus,
        archived?: bool,
        after?: Number,
        before?: Number,
        cursor?: String,
        limit?: Number,
    }

    struct SearchConversation {
        id: Number,
        title: String,
        created_at: String,
    }

    enum ConversationSearchHitRole { User = "user", Assistant = "assistant" }

    pub struct ConversationSearchHit {
        conversation: SearchConversation,
        entry_id: Number,
        message_id: String,
        role: ConversationSearchHitRole,
        snippet: String,
        timestamp?: Number,
        href: String,
    }

    pub struct ConversationSearchResult {
        items: Vec<ConversationSearchHit>,
        next_cursor: Nullable<String>,
        scanned: Number,
        warning: String,
    }
}
