//! Readiness check (docs/spec/project-portal.md §8): read-only, never prints a secret.
//! Same checks, ids and exit codes as `server.py --check`.

use serde_json::{Value, json};

use crate::portal::{Portal, text};
use crate::util::{char_len, is_mm_id};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Status {
    Pass,
    Warn,
    Manual,
    Blocked,
    Fail,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Warn => "WARN",
            Self::Manual => "MANUAL",
            Self::Blocked => "BLOCKED",
            Self::Fail => "FAIL",
        }
    }

    /// 0 PASS (WARN included), 1 FAIL, 2 MANUAL, 3 BLOCKED.
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Pass | Self::Warn => 0,
            Self::Fail => 1,
            Self::Manual => 2,
            Self::Blocked => 3,
        }
    }
}

pub struct Row {
    pub status: Status,
    pub id: &'static str,
    pub message: String,
}

fn row(status: Status, id: &'static str, message: impl Into<String>) -> Row {
    Row {
        status,
        id,
        message: message.into(),
    }
}

pub fn readiness(portal: &Portal, smtp: bool) -> Vec<Row> {
    let config = portal.config();
    let env = config.env();
    let get = |key: &str| env.get(key).cloned().unwrap_or_default();
    let mut out = Vec::new();
    let secret_len = char_len(&get("OAOS_PORTAL_CALLBACK_SECRET"));
    out.push(if secret_len >= 32 {
        row(
            Status::Pass,
            "callback-secret",
            format!("set ({secret_len} characters)"),
        )
    } else {
        row(
            Status::Fail,
            "callback-secret",
            "OAOS_PORTAL_CALLBACK_SECRET absent or shorter than 32",
        )
    });
    out.push(if config.apply_open() {
        row(Status::Pass, "apply", "applications are open")
    } else {
        row(
            Status::Manual,
            "apply",
            "OAOS_PORTAL_APPLY=off: applications are closed",
        )
    });
    let (status, me) = portal.out.mm("GET", "/users/me", None);
    let me = me
        .filter(|m| status == 200 && m.is_object())
        .unwrap_or(Value::Null);
    let bot_id = me.get("id").and_then(Value::as_str).map(str::to_owned);
    let username = text(me.get("username"));
    if get("MATTERMOST_TOKEN").is_empty() {
        out.push(row(
            Status::Blocked,
            "mattermost-token",
            "MATTERMOST_TOKEN absent (G7)",
        ));
    } else if bot_id.is_none() {
        out.push(row(
            Status::Fail,
            "mattermost-token",
            format!(
                "MATTERMOST_TOKEN rejected by {} (HTTP {status})",
                config.mm_api
            ),
        ));
    } else if me.get("is_bot") != Some(&Value::Bool(true)) {
        out.push(row(
            Status::Fail,
            "mattermost-bot",
            format!("token belongs to a person (@{username}), not a bot account (G7)"),
        ));
    } else if text(me.get("roles"))
        .split_whitespace()
        .any(|r| r == "system_admin")
    {
        out.push(row(
            Status::Fail,
            "mattermost-bot",
            format!("bot @{username} is a system administrator; G7 needs a non-admin bot"),
        ));
    } else {
        out.push(row(
            Status::Pass,
            "mattermost-bot",
            format!("bot @{username} without administrator role"),
        ));
    }
    let team = get("OAOS_PORTAL_TEAM_ID");
    if bot_id.is_some() {
        let (status, teams) = portal.out.mm("GET", "/users/me/teams", None);
        let mut names: Vec<(String, String)> = teams
            .filter(|_| status == 200)
            .and_then(|t| t.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .map(|t| (text(t.get("id")), text(t.get("name"))))
            .collect();
        names.sort_by(|a, b| a.1.cmp(&b.1));
        if let Some((_, name)) = names.iter().find(|(id, _)| is_mm_id(&team) && *id == team) {
            out.push(row(
                Status::Pass,
                "team",
                format!("OAOS_PORTAL_TEAM_ID = {name} (the bot is a member)"),
            ));
        } else if is_mm_id(&team) {
            out.push(row(
                Status::Fail,
                "team",
                "OAOS_PORTAL_TEAM_ID is not a team of the bot",
            ));
        } else {
            let list: Vec<String> = names
                .iter()
                .map(|(id, name)| format!("{name} ({id})"))
                .collect();
            let list = if list.is_empty() {
                "none".to_owned()
            } else {
                list.join(", ")
            };
            out.push(row(
                Status::Blocked,
                "team",
                format!("OAOS_PORTAL_TEAM_ID absent; the bot's teams: {list}"),
            ));
        }
    }
    let admins = portal.admins();
    if admins.is_empty() {
        out.push(row(
            Status::Blocked,
            "admins",
            "OAOS_PORTAL_ADMINS has no Mattermost user ID",
        ));
    } else if bot_id.is_some() {
        let mut bad = Vec::new();
        let mut email_seen = false;
        for admin in &admins {
            let (allowed, user) = portal.decider_allowed(admin, &team);
            let is_bot = user.as_ref().and_then(|u| u.get("is_bot")) == Some(&Value::Bool(true));
            if !allowed || is_bot {
                bad.push(admin.clone());
            }
            email_seen |= !text(user.as_ref().and_then(|u| u.get("email"))).is_empty();
        }
        out.push(if bad.is_empty() {
            row(
                Status::Pass,
                "admins",
                format!(
                    "{} administrator(s), each a system or team admin",
                    admins.len()
                ),
            )
        } else {
            row(
                Status::Fail,
                "admins",
                format!(
                    "{} of {} are not active administrators: {}",
                    bad.len(),
                    admins.len(),
                    bad.join(", ")
                ),
            )
        });
        out.push(if email_seen {
            row(Status::Pass, "mattermost-email", "the bot can read user e-mail addresses (sign-up matching works)")
        } else {
            row(Status::Warn, "mattermost-email", "the bot cannot read e-mail addresses; enable PrivacySettings.ShowEmailAddress or sign-ups are never matched")
        });
    }
    let missing: Vec<&str> = [
        "OAOS_MAIL_ADDRESS",
        "OAOS_MAIL_PASSWORD",
        "OAOS_MAIL_SMTP_HOST",
    ]
    .into_iter()
    .filter(|k| get(k).is_empty())
    .collect();
    if !missing.is_empty() {
        out.push(row(
            Status::Blocked,
            "mail",
            format!("G9 bot mailbox settings absent: {}", missing.join(", ")),
        ));
    } else if smtp {
        let address = get("OAOS_MAIL_ADDRESS");
        out.push(
            match portal.out.smtp_login(
                &get("OAOS_MAIL_SMTP_HOST"),
                &address,
                &get("OAOS_MAIL_PASSWORD"),
            ) {
                Ok(()) => row(
                    Status::Pass,
                    "mail",
                    format!("SMTP login as {address} succeeded (no mail sent)"),
                ),
                Err(error) => row(
                    Status::Fail,
                    "mail",
                    format!("SMTP login failed: {}", error.name()),
                ),
            },
        );
    } else {
        out.push(row(
            Status::Pass,
            "mail",
            "G9 settings present (login not tested; use --smtp)",
        ));
    }
    if get("OUTLINE_API_TOKEN").is_empty() {
        let hint = if get("OUTLINE_API_KEY").is_empty() {
            ""
        } else {
            " (OUTLINE_API_KEY is set, but G8 needs a non-admin agent account's token under OUTLINE_API_TOKEN)"
        };
        out.push(row(
            Status::Blocked,
            "outline",
            format!("OUTLINE_API_TOKEN absent{hint}"),
        ));
    } else {
        let (status, info) = portal.out.outline("auth.info", &json!({}));
        let data = info
            .filter(|_| status == 200)
            .and_then(|i| i.get("data").cloned())
            .unwrap_or(Value::Null);
        let user = data.get("user").cloned().unwrap_or(Value::Null);
        if !user.is_object() {
            out.push(row(
                Status::Fail,
                "outline",
                format!(
                    "OUTLINE_API_TOKEN rejected by {} (HTTP {status})",
                    config.outline_api
                ),
            ));
        } else if text(user.get("role")) == "admin"
            || user.get("isAdmin") == Some(&Value::Bool(true))
        {
            out.push(row(Status::Fail, "outline", format!(
                "token belongs to an Outline administrator ({}); G8 needs a member/editor agent account",
                text(user.get("name"))
            )));
        } else {
            let same =
                text(user.get("email")).to_lowercase() == get("OAOS_MAIL_ADDRESS").to_lowercase();
            let note = if same {
                ""
            } else {
                "; its e-mail differs from OAOS_MAIL_ADDRESS (G8)"
            };
            out.push(row(
                if same { Status::Pass } else { Status::Warn },
                "outline",
                format!(
                    "agent account {} ({}){note}",
                    text(user.get("name")),
                    text(user.get("role"))
                ),
            ));
            let invites =
                data.pointer("/team/preferences/membersCanInvite") == Some(&Value::Bool(true));
            out.push(if invites {
                row(Status::Pass, "outline-invite", "members may invite")
            } else {
                row(Status::Warn, "outline-invite", "members cannot invite; approvals will leave the Outline invite to an administrator")
            });
        }
    }
    if config.callback_url.is_empty() {
        out.push(row(
            Status::Fail,
            "callback-url",
            "OAOS_PORTAL_PUBLIC_URL (or OAOS_PORTAL_CALLBACK_URL) is not set",
        ));
    } else {
        let url = format!("{}/api/portal/health", config.callback_url);
        let ok = ureq::get(&url)
            .config()
            .timeout_global(Some(std::time::Duration::from_secs(10)))
            .build()
            .call()
            .is_ok_and(|r| r.status() == 200);
        out.push(if ok {
            row(Status::Pass, "callback-url", format!("{}/api/portal/decide is reachable", config.callback_url))
        } else {
            row(Status::Fail, "callback-url", format!(
                "{}/api/portal/health is not reachable from this host (Mattermost buttons call it)",
                config.callback_url
            ))
        });
    }
    out
}

/// Prints the rows (text or JSON) and returns the exit code.
pub fn run(portal: &Portal, as_json: bool, smtp: bool) -> u8 {
    let rows = readiness(portal, smtp);
    let worst = rows.iter().map(|r| r.status).max().unwrap_or(Status::Pass);
    if as_json {
        let checks: Vec<Value> = rows
            .iter()
            .map(|r| json!({"status": r.status.label(), "id": r.id, "message": r.message}))
            .collect();
        println!("{}", json!({"result": worst.label(), "checks": checks}));
    } else {
        for r in &rows {
            println!("{:<7} {:<17} {}", r.status.label(), r.id, r.message);
        }
        println!("result: {}", worst.label());
    }
    worst.exit_code()
}
