use serde_json::Number;

contracts! {
    pub struct AttachmentInput {
        name: String,
        mime_type: String,
        data: String,
    }

    enum AttachmentSummaryKind { Image = "image", Text = "text" }

    pub struct AttachmentSummary {
        kind: AttachmentSummaryKind,
        name: String,
        mime_type: String,
        size: Number,
        index?: Number,
        url?: String,
    }
}
