//! Outbound calls: Mattermost and Outline APIs, SMTP mail, gateway restart.

use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use lettre::message::header::ContentType;
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::{Message, SmtpTransport, Transport as _};
use serde_json::{Value, json};

use crate::config::Config;
use crate::util::is_mm_id;

pub struct Outbound {
    pub config: Config,
    agent: ureq::Agent,
    restart_lock: Mutex<()>,
}

/// Why a mail could not be sent; the name is what the audit records.
#[derive(Debug)]
pub enum MailError {
    Settings,
    Address,
    Smtp,
}

impl MailError {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Settings => "MailSettingsMissing",
            Self::Address => "MailAddressError",
            Self::Smtp => "SmtpError",
        }
    }
}

impl Outbound {
    pub fn new(config: Config) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(10)))
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            config,
            agent,
            restart_lock: Mutex::new(()),
        }
    }

    /// Returns (status, JSON body). Network errors return (0, None).
    /// `extra` headers are added to every request (Outline needs `X-Forwarded-Proto`).
    fn api(
        &self,
        method: &str,
        url: &str,
        token: &str,
        body: Option<&Value>,
        extra: &[(&str, &str)],
    ) -> (u16, Option<Value>) {
        let auth = format!("Bearer {token}");
        let result = if method == "GET" {
            let mut request = self
                .agent
                .get(url)
                .header("Authorization", &auth)
                .header("Accept", "application/json");
            for (name, value) in extra {
                request = request.header(*name, *value);
            }
            request.call()
        } else {
            let mut request = self
                .agent
                .post(url)
                .header("Authorization", &auth)
                .header("Accept", "application/json");
            for (name, value) in extra {
                request = request.header(*name, *value);
            }
            match body {
                Some(body) => request.send_json(body),
                None => request.send_empty(),
            }
        };
        let Ok(mut response) = result else {
            return (0, None);
        };
        let status = response.status().as_u16();
        let parsed = response
            .body_mut()
            .read_to_string()
            .ok()
            .filter(|raw| !raw.is_empty())
            .and_then(|raw| serde_json::from_str(&raw).ok());
        (status, parsed)
    }

    pub fn mm(&self, method: &str, path: &str, body: Option<&Value>) -> (u16, Option<Value>) {
        let token = self.config.env_value("MATTERMOST_TOKEN");
        if token.is_empty() {
            return (0, None);
        }
        self.api(
            method,
            &format!("{}/api/v4{path}", self.config.mm_api),
            &token,
            body,
            &[],
        )
    }

    pub fn outline(&self, path: &str, body: &Value) -> (u16, Option<Value>) {
        let token = self.config.env_value("OUTLINE_API_TOKEN");
        if token.is_empty() {
            return (0, None);
        }
        // Outline with FORCE_HTTPS=true refuses plain loopback requests (405) unless the proxy
        // header says the original request was HTTPS, as nginx would (P-09).
        self.api(
            "POST",
            &format!("{}/api/{path}", self.config.outline_api),
            &token,
            Some(body),
            &[("X-Forwarded-Proto", "https")],
        )
    }

    pub fn send_mail(&self, to: &str, subject: &str, text: &str) -> Result<(), MailError> {
        let env = self.config.env();
        let get = |key: &str| env.get(key).cloned().unwrap_or_default();
        let (sender, password, host) = (
            get("OAOS_MAIL_ADDRESS"),
            get("OAOS_MAIL_PASSWORD"),
            get("OAOS_MAIL_SMTP_HOST"),
        );
        if sender.is_empty() || password.is_empty() || host.is_empty() {
            return Err(MailError::Settings);
        }
        let message = Message::builder()
            .from(
                format!("OAOS Project <{sender}>")
                    .parse()
                    .map_err(|_| MailError::Address)?,
            )
            .to(to.parse().map_err(|_| MailError::Address)?)
            .subject(subject)
            .header(ContentType::TEXT_PLAIN)
            .body(text.to_owned())
            .map_err(|_| MailError::Address)?;
        let builder = if self.config.smtp_plain {
            SmtpTransport::builder_dangerous(&host)
        } else {
            SmtpTransport::starttls_relay(&host).map_err(|_| MailError::Smtp)?
        };
        let mailer = builder
            .port(self.config.smtp_port)
            .credentials(Credentials::new(sender, password))
            .authentication(vec![Mechanism::Plain, Mechanism::Login])
            .timeout(Some(Duration::from_secs(20)))
            .build();
        mailer
            .send(&message)
            .map(|_| ())
            .map_err(|_| MailError::Smtp)
    }

    /// Connects, upgrades with STARTTLS (unless the test-only plain mode) and logs in; sends nothing.
    pub fn smtp_login(&self, host: &str, user: &str, password: &str) -> Result<(), MailError> {
        use lettre::transport::smtp::client::{SmtpConnection, TlsParameters};
        use lettre::transport::smtp::extension::ClientId;
        let hello = ClientId::default();
        let mut connection = SmtpConnection::connect(
            (host, self.config.smtp_port),
            Some(Duration::from_secs(20)),
            &hello,
            None,
            None,
        )
        .map_err(|_| MailError::Smtp)?;
        if !self.config.smtp_plain {
            let tls = TlsParameters::new(host.to_owned()).map_err(|_| MailError::Smtp)?;
            connection
                .starttls(&tls, &hello)
                .map_err(|_| MailError::Smtp)?;
        }
        let result = connection
            .auth(
                &[Mechanism::Plain, Mechanism::Login],
                &Credentials::new(user.to_owned(), password.to_owned()),
            )
            .map(|_| ())
            .map_err(|_| MailError::Smtp);
        let _ = connection.quit();
        result
    }

    pub fn bot_id(&self) -> Option<String> {
        match self.mm("GET", "/users/me", None) {
            (200, Some(body)) => body.get("id").and_then(Value::as_str).map(str::to_owned),
            _ => None,
        }
    }

    pub fn dm(&self, user_id: &str, message: &str, attachments: Option<&Value>) -> bool {
        let Some(bot) = self.bot_id() else {
            return false;
        };
        if !is_mm_id(user_id) {
            return false;
        }
        let (status, channel) = self.mm("POST", "/channels/direct", Some(&json!([bot, user_id])));
        let Some(channel) = channel.filter(|c| c.is_object() && (status == 200 || status == 201))
        else {
            return false;
        };
        let mut post = json!({"channel_id": channel.get("id").cloned().unwrap_or(Value::Null), "message": message});
        if let Some(attachments) =
            attachments.filter(|a| a.as_array().is_some_and(|a| !a.is_empty()))
        {
            post["props"] = json!({"attachments": attachments});
        }
        let (status, _) = self.mm("POST", "/posts", Some(&post));
        status == 200 || status == 201
    }

    /// Runs the restart command (120 s limit); true on exit status 0.
    pub fn restart_gateway(&self) -> bool {
        let _guard = self
            .restart_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some((program, args)) = self.config.restart_cmd.split_first() else {
            return false;
        };
        let Ok(mut child) = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return false;
        };
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(100))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
            }
        }
    }
}
