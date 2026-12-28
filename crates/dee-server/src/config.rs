use dee_protocol::model_settings::{ModelChoice, ModelSettings};
use rusqlite::{Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{env, fs};

pub fn env_value(key: &str) -> String {
    env::var(key).unwrap_or_default()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Model {
    pub id: String,
    name: Option<String>,
    provider: String,
    pub model: String,
    pub base_url: String,
    pub api_key: String,
    context_window: Option<u32>,
    max_tokens: Option<u32>,
}

pub struct Catalog {
    entries: Vec<Model>,
    pub active: Option<usize>,
}

impl Catalog {
    pub fn load(db: &Connection) -> Result<Self, String> {
        let file = env_value("LLM_MODELS_FILE");
        let mut entries: Vec<Model> = if !file.is_empty() {
            serde_json::from_slice(&fs::read(file).map_err(|_| "无法读取模型目录")?)
                .map_err(|_| "模型目录格式错误")?
        } else {
            let mut provider = env_value("LLM_API");
            if provider.is_empty() {
                provider = "codex".into()
            }
            let entry = Model {
                id: "default".into(),
                name: Some("默认模型".into()),
                provider,
                model: env_value("LLM_MODEL"),
                base_url: env_value("LLM_BASE_URL"),
                api_key: env_value("LLM_API_KEY"),
                context_window: None,
                max_tokens: None,
            };
            if entry.model.is_empty() && entry.api_key.is_empty() && entry.base_url.is_empty() {
                vec![]
            } else {
                vec![entry]
            }
        };
        let mut ids = std::collections::HashSet::new();
        for entry in &mut entries {
            let valid = |s: &str, n: usize| {
                !s.is_empty() && s.len() <= n && s.trim() == s && !s.contains(char::is_control)
            };
            if entry.provider != "codex" {
                return Err("Rust 服务只支持 codex，请显式核对模型目录和 Responses 接口".into());
            }
            if !valid(&entry.id, 200)
                || !ids.insert(entry.id.clone())
                || !valid(&entry.model, 200)
                || entry.model.starts_with('-')
                || !valid(&entry.api_key, 8192)
                || !valid(&entry.base_url, 2048)
                || entry.name.as_ref().is_some_and(|n| !valid(n, 200))
                || entry.max_tokens == Some(0)
                || entry.max_tokens.unwrap_or(8192) > entry.context_window.unwrap_or(128000)
            {
                return Err("模型目录或 LLM_* 参数无效".into());
            }
            let u = url::Url::parse(&entry.base_url).map_err(|_| "模型地址无效")?;
            if !matches!(u.scheme(), "http" | "https")
                || !u[url::Position::BeforeUsername..url::Position::BeforeHost].is_empty()
                || u.host().is_none()
                || u.fragment().is_some()
                || u.query().is_some()
            {
                return Err("模型地址无效".into());
            }
        }
        let saved = Self::selection(db).map_err(|_| "读取模型选择失败")?;
        let active = entries
            .iter()
            .position(|m| Some(&m.id) == saved.as_ref())
            .or_else(|| (!entries.is_empty()).then_some(0));
        Ok(Self { entries, active })
    }

    fn selection(db: &Connection) -> rusqlite::Result<Option<String>> {
        db.query_row("SELECT value FROM settings WHERE key='model'", [], |r| {
            r.get(0)
        })
        .optional()
    }
    pub fn model(&self) -> Option<&Model> {
        self.active.map(|i| &self.entries[i])
    }
    pub fn settings(
        &self,
        db: &Connection,
        update: Option<&Value>,
    ) -> rusqlite::Result<(u16, Value)> {
        if let Some(body) = update {
            let id = body["modelId"].as_str().unwrap_or_default();
            if !body.as_object().is_some_and(|obj| obj.len() == 1)
                || !self.entries.iter().any(|m| m.id == id)
            {
                return Ok((400, json!({"error":"请选择服务器目录中的模型"})));
            }
            db.execute("INSERT OR REPLACE INTO settings VALUES('model',?)", [id])?;
        }
        let active = self.model().map_or("", |m| &m.id);
        let selected = Self::selection(db)?
            .filter(|id| self.entries.iter().any(|m| m.id == *id))
            .unwrap_or_else(|| active.to_owned());
        let models = self
            .entries
            .iter()
            .map(|model| ModelChoice {
                id: model.id.clone(),
                name: model.name.as_ref().unwrap_or(&model.id).clone(),
            })
            .collect();
        let settings = ModelSettings {
            models,
            restart_required: active != selected,
            active_model: active.to_owned(),
            selected_model: selected,
        };
        Ok((200, json!(settings)))
    }
}
