contracts! {
    pub enum ModelProvider {
        OpenaiCompletions = "openai-completions",
        OpenaiResponses = "openai-responses",
        AnthropicMessages = "anthropic-messages",
    }

    pub struct ModelSettingsInput {
        model_id: String,
    }

    struct ModelChoice {
        id: String,
        name: String,
    }

    pub struct ModelSettings {
        models: Vec<ModelChoice>,
        selected_model: String,
        active_model: String,
        restart_required: bool,
    }
}
