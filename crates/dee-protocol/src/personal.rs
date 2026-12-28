use crate::schema::Nullable;
use serde_json::Number;

contracts! {
    enum DecisionStatus { Pending = "pending", Approved = "approved", Rejected = "rejected" }

    enum DecisionSource { User = "user", Agent = "agent" }

    pub struct Decision {
        id: String,
        status: DecisionStatus,
        source: DecisionSource,
        created_at: Number,
        decided_at: Nullable<Number>,
    }

    pub struct MemoryProvenance {
        conversation_id: Nullable<Number>,
        message_id: Nullable<String>,
        quote: Nullable<String>,
        quote_truncated: bool,
    }

    pub struct MemoryRevision {
        revision: Number,
        text: String,
        status: DecisionStatus,
        source: DecisionSource,
        provenance: MemoryProvenance,
        changed_at: Number,
    }

    pub struct MemoryItem {
        .. decision: Decision,
        text: String,
        provenance?: MemoryProvenance,
        revision?: Number,
        history?: Vec<MemoryRevision>,
        updated_at?: Number,
    }

    pub struct SkillItem {
        .. decision: Decision,
        name: String,
        description: String,
        body: String,
    }

    pub struct KnowledgeStatus {
        enabled: bool,
        reason?: String,
        root?: String,
        allow: Vec<String>,
    }

    pub struct KnowledgeHit {
        path: String,
        status: String,
        revision: String,
        line: Number,
        end_line: Number,
        excerpt: String,
        score: Number,
    }

    pub struct PersonalData {
        memory: Vec<MemoryItem>,
        skills: Vec<SkillItem>,
        knowledge: KnowledgeStatus,
    }

    /// base 可选；存在时事务比较文本字段和 status，不同返回 409。编辑不改变审批状态。
    /// memory 保留 Markdown 换行；单条 280 字、最多 30 条已批准记忆；保存容量独立于提示词预算，禁止凭据。
    pub struct MemoryEditRequest {
        text: String,
        base?: MemoryItem,
    }

    pub struct SkillEditRequest {
        name: String,
        description: String,
        body: String,
        base?: SkillItem,
    }
}
