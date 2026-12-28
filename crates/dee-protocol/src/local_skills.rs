contracts! {
    pub struct LocalSkillRoot {
        id: String,
        label: String,
        path: String,
        exists: bool,
        custom: bool,
    }

    pub struct LocalSkillLocation {
        root_id: String,
        label: String,
        path: String,
    }

    pub struct LocalSkillSummary {
        id: String,
        name: String,
        description: String,
        locations: Vec<LocalSkillLocation>,
        issue?: String,
    }

    pub struct LocalSkillsSnapshot {
        roots: Vec<LocalSkillRoot>,
        skills: Vec<LocalSkillSummary>,
        warnings: Vec<String>,
    }

    pub struct LocalSkillDetail {
        .. summary: LocalSkillSummary,
        content: String,
        file_path: String,
    }

    pub struct LocalSkillImport {
        snapshot: LocalSkillsSnapshot,
        skill_id: String,
    }
}
