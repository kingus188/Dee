use crate::schema::Nullable;
use serde_json::Number;

contracts! {
    pub struct DailyReport {
        date: String,
        markdown: String,
        revision: Number,
        updated_at: String,
    }

    pub struct DailyReportSummary {
        date: String,
        revision: Number,
        updated_at: String,
    }

    pub struct DailyReportInput {
        markdown: String,
        revision: Nullable<Number>,
    }
}
