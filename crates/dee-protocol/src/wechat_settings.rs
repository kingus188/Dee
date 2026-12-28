contracts! {
    pub struct WechatSettingsInput {
        enabled: bool,
        send_url: String,
        regenerate?: bool,
    }

    pub struct WechatSettings {
        enabled: bool,
        send_url: String,
        webhook_key: String,
        send_token: String,
        restart_required: bool,
    }
}
