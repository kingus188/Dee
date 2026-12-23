use super::*;
use store::{Login, Tokens, valid_ids};

const SCOPE: &str = "https://graph.microsoft.com/Mail.Read offline_access";

pub(super) fn trusted(link: &str) -> bool {
    Url::parse(link).is_ok_and(|u| {
        u.scheme() == "https"
            && matches!(
                u.host_str(),
                Some(
                    "microsoft.com"
                        | "www.microsoft.com"
                        | "login.microsoft.com"
                        | "login.microsoftonline.com"
                )
            )
            && u.port().is_none()
            && u.username().is_empty()
            && u.password().is_none()
    })
}

fn ttl(v: &Value) -> Read<i64> {
    v["expires_in"]
        .as_i64()
        .filter(|s| *s > 0 && *s <= i64::MAX / 2000)
        .map(|s| s * 1000)
        .ok_or_else(|| error(502, INVALID))
}

fn denied(data: &Value) -> Reply {
    let mfa = data["error_codes"].as_array().is_some_and(|codes| {
        codes
            .iter()
            .any(|n| matches!(n.as_i64(), Some(50076 | 50079 | 50158 | 53003)))
    });
    match text(&data["error"]) {
        "authorization_declined" | "access_denied" => {
            error(403, "微软授权被拒绝，请检查 Mail.Read 权限和租户策略")
        }
        code if mfa || code == "interaction_required" => {
            error(409, "公司要求 MFA 或条件访问验证，请使用微软交互登录")
        }
        "expired_token" | "invalid_grant" => error(409, "微软登录已失效，请重新登录"),
        "invalid_client" | "unauthorized_client" | "invalid_scope" => error(
            400,
            "请检查 Tenant ID、Client ID、公共客户端及 Mail.Read 委托权限配置",
        ),
        _ => error(502, "微软授权暂不可用，请检查租户策略后重试"),
    }
}

impl State {
    async fn post(
        &self,
        client: &Client,
        path: &str,
        fields: &[(&str, &str)],
    ) -> Read<(bool, Value)> {
        let s = &self.settings;
        valid_ids(&s.tenant_id, &s.client_id)?;
        let mut form = vec![("client_id", s.client_id.as_str())];
        form.extend_from_slice(fields);
        let response = client
            .post(format!(
                "https://login.microsoftonline.com/{}/oauth2/v2.0/{path}",
                s.tenant_id
            ))
            .form(&form)
            .send()
            .await
            .map_err(|_| error(502, "无法连接微软登录服务，请稍后重试"))?;
        let ok = response.status().is_success();
        Ok((ok, response.json().await.map_err(|_| error(502, INVALID))?))
    }

    fn accept(&mut self, data: &Value) -> Read<()> {
        let access = text(&data["access_token"]);
        let refresh = data["refresh_token"]
            .as_str()
            .or_else(|| self.tokens.as_ref().map(|t| t.refresh_token.as_str()))
            .unwrap_or("");
        if access.is_empty() {
            return Err(error(502, INVALID));
        }
        if refresh.is_empty() {
            return Err(error(
                409,
                "未获离线访问权限，请重新登录并允许 offline_access",
            ));
        }
        self.tokens = Some(Tokens {
            access_token: access.into(),
            refresh_token: refresh.into(),
            expires_at: ms() + ttl(data)? - 60_000,
        });
        self.account_login_blocked = false;
        self.error.clear();
        Ok(())
    }

    pub(super) async fn begin(&mut self, app: &App, client: &Client) -> Read<()> {
        if !self.settings.enabled {
            return Err(error(409, "请先保存并启用 Outlook 配置"));
        }
        valid_ids(&self.settings.tenant_id, &self.settings.client_id)?;
        self.settings.auth_mode = "device".into();
        self.reset(&app.locked(), false)?;
        let (ok, data) = self.post(client, "devicecode", &[("scope", SCOPE)]).await?;
        if !ok {
            return Err(denied(&data));
        }
        self.login = Some(device(&data)?);
        self.persist(&app.locked())
    }

    pub(super) async fn poll(&mut self, client: &Client) -> Read<()> {
        let Some(login) = self.login.as_mut() else {
            return Ok(());
        };
        if login.expires_at <= ms() {
            self.login = None;
            return Err(error(409, "登录代码已过期，请重新登录"));
        }
        login.next_poll = ms() + login.interval;
        let code = login.device_code.clone();
        let (ok, data) = self
            .post(
                client,
                "token",
                &[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("device_code", &code),
                ],
            )
            .await?;
        self.polled(ok, &data)
    }

    pub(super) fn polled(&mut self, ok: bool, data: &Value) -> Read<()> {
        let login = self
            .login
            .as_mut()
            .ok_or_else(|| error(409, "邮件登录已取消"))?;
        match text(&data["error"]) {
            "authorization_pending" => return Ok(()),
            "slow_down" => {
                login.interval += 5000;
                login.next_poll = ms() + login.interval;
                return Ok(());
            }
            _ => {}
        }
        self.login = None;
        if !ok {
            return Err(denied(data));
        }
        self.accept(data)?;
        self.next_sync = 0;
        Ok(())
    }

    pub(super) async fn refresh_token(&mut self, client: &Client) -> Read<()> {
        let token = self
            .tokens
            .as_ref()
            .ok_or_else(|| error(409, "请先在设置中登录 Outlook"))?;
        if token.expires_at > ms() {
            return Ok(());
        }
        let (ok, data) = self
            .post(
                client,
                "token",
                &[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", &token.refresh_token),
                    ("scope", SCOPE),
                ],
            )
            .await?;
        self.refreshed(ok, &data)
    }

    pub(super) fn refreshed(&mut self, ok: bool, data: &Value) -> Read<()> {
        if !ok {
            if matches!(
                text(&data["error"]),
                "invalid_grant" | "interaction_required"
            ) {
                self.tokens = None;
                self.account_login_blocked = self.settings.auth_mode == "account";
            }
            return Err(denied(data));
        }
        self.accept(data)
    }

    pub(super) async fn prepare(
        &mut self,
        app: &App,
        client: &Client,
        source: &Path,
        explicit: bool,
    ) -> Read<()> {
        let a = account(source)?;
        let tenant = text(&a["tenantId"]);
        let client_id = text(&a["clientId"]);
        valid_ids(tenant, client_id)?;
        let key = fingerprint(&a);
        if !explicit && self.revision == 0 {
            let file = app
                .locked()
                .path()
                .filter(|name| !name.is_empty())
                .map(|name| Path::new(name).with_file_name("agent.sqlite"));
            if let Some(file) = file {
                allowed(legacy(&file)?.as_ref(), &a)?;
            }
        }
        if explicit || self.account_key.as_ref() != Some(&key) {
            self.settings = store::Settings {
                enabled: true,
                tenant_id: tenant.into(),
                client_id: client_id.into(),
                auth_mode: "account".into(),
            };
            self.reset(&app.locked(), false)?;
            self.account_key = Some(key);
        }
        if self.tokens.is_some() {
            return Ok(());
        }
        if self.account_login_blocked {
            return Err(error(409, "已有账号登录已停止，请核对配置后手动重连"));
        }
        // Persist the stop before sending so a crash cannot replay a failed password.
        self.account_login_blocked = true;
        self.login_after = ms() + 60_000;
        self.persist(&app.locked())?;
        let (ok, data) = self
            .post(
                client,
                "token",
                &[
                    ("grant_type", "password"),
                    ("username", text(&a["username"])),
                    ("password", text(&a["password"])),
                    ("scope", SCOPE),
                ],
            )
            .await?;
        if !ok {
            return Err(denied(&data));
        }
        if account(source)? != a {
            return Err(error(409, "账号配置已更改，请重新连接"));
        }
        self.accept(&data)?;
        self.persist(&app.locked())
    }
}

pub(super) fn device(data: &Value) -> Read<Login> {
    let link = text(&data["verification_uri"]);
    let code = text(&data["device_code"]);
    let user = text(&data["user_code"]);
    if code.is_empty() || user.is_empty() || !trusted(link) {
        return Err(error(502, "微软设备登录响应无效"));
    }
    let interval = data["interval"].as_i64().unwrap_or(5).clamp(5, 86400) * 1000;
    Ok(Login {
        device_code: code.into(),
        user_code: user.into(),
        verification_uri: link.into(),
        expires_at: ms() + ttl(data)?,
        interval,
        next_poll: ms() + interval,
    })
}
