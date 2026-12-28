use crate::schema::Nullable;
use serde_json::Number;

contracts! {
    enum MailAuthMode { Device = "device", Account = "account" }

    pub struct MailSettingsInput {
        enabled: bool,
        tenant_id: String,
        client_id: String,
        auth_mode?: MailAuthMode,
    }

    struct MailStatusLogin {
        user_code: String,
        verification_uri: String,
        expires_at: Number,
    }

    pub struct MailStatus {
        enabled: bool,
        tenant_id: String,
        client_id: String,
        connected: bool,
        offline: bool,
        last_success_at: Nullable<String>,
        error: String,
        syncing: bool,
        initial_complete: bool,
        auth_mode: MailAuthMode,
        saved_account_available: bool,
        login: Nullable<MailStatusLogin>,
    }

    enum MailMessageImportance { Low = "low", Normal = "normal", High = "high" }

    pub struct MailMessage {
        id: String,
        subject: String,
        sender: String,
        address: String,
        received_at: String,
        preview: String,
        is_read: bool,
        has_attachments: bool,
        importance?: MailMessageImportance,
    }

    pub struct MailNotice {
        sequence: Number,
        message: MailMessage,
    }

    struct MailNoticesDelivery {
        id: String,
        token: String,
        lease_until: Number,
    }

    pub struct MailNotices {
        latest: Number,
        items: Vec<MailNotice>,
        /// Delivery responses may summarize more messages than the bounded preview list.
        cursor?: Number,
        total?: Number,
        urgent?: bool,
        delivery?: MailNoticesDelivery,
    }
}
