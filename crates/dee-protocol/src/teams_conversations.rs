use crate::schema::Nullable;

contracts! {
    @teams_triage::{TeamsTriageItem};

    enum TeamsConversationKind {
        OneOnOne = "oneOnOne",
        Group = "group",
        Meeting = "meeting",
        Unknown = "unknown",
    }

    /// Online Teams views. Counts describe loaded pages, never unread state.
    pub struct TeamsConversation {
        id: String,
        title: String,
        kind: TeamsConversationKind,
        updated_at?: String,
        preview?: String,
        source_url?: String,
    }

    pub struct TeamsConversationList {
        available: bool,
        can_send?: bool,
        items: Vec<TeamsConversation>,
        next_cursor: Nullable<String>,
        fetched_at: String,
    }

    pub struct TeamsConversationReply {
        request_id: String,
        chat_id: String,
        text: String,
    }

    enum TeamsConversationReplyResultState {
        Sending = "sending",
        Sent = "sent",
        Rejected = "rejected",
        Unknown = "unknown",
    }

    pub struct TeamsConversationReplyResult {
        request_id: String,
        chat_id: String,
        state: TeamsConversationReplyResultState,
        error?: String,
    }

    enum TeamsConversationMediaKind { Image = "image", File = "file" }

    pub struct TeamsConversationMedia {
        id: String,
        name: String,
        kind: TeamsConversationMediaKind,
        status: String,
        url?: String,
        preview_url?: String,
    }

    enum TeamsDirection { In = "in", Out = "out", Unknown = "unknown" }

    pub struct TeamsChatRecord {
        chat_id: String,
        id: String,
        chat_label: String,
        sender: String,
        created_at: String,
        text: String,
        direction?: TeamsDirection,
        deleted?: bool,
        media: Vec<TeamsConversationMedia>,
    }

    pub struct TeamsConversationMessage {
        id: String,
        chat_id: String,
        sender_name: String,
        direction: TeamsDirection,
        created_at: String,
        modified_at?: String,
        text: String,
        deleted: bool,
        unavailable: bool,
        source_url?: String,
        media: Vec<TeamsConversationMedia>,
        suggestion?: TeamsTriageItem,
    }

    pub struct TeamsConversationMessages {
        chat_id: String,
        items: Vec<TeamsConversationMessage>,
        next_cursor: Nullable<String>,
        fetched_at: String,
    }
}
