//! The email channel (design §6.1): SMTP submission with a synchronous
//! client, implicit TLS on 465 or STARTTLS on 587, authenticated with a
//! username and password from the environment. Sending only; a mail carries
//! one Open link and no other actions (§5.3).

use super::render::{render_email, EmailContent};
use super::{Capabilities, ChannelRef, DeliveryError, NotifyChannel, Rendered};
use lettre::message::header::{HeaderName, HeaderValue};
use lettre::message::{Mailbox, MultiPart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{Message, SmtpTransport, Transport};
use serde::{Deserialize, Serialize};
use std::time::Duration;

const DEFAULT_PORT: u16 = 465;
const DEFAULT_TIMEOUT_SECONDS: u64 = 30;

/// `[notifications.email]` in a sending device's `daemon.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmailChannelConfig {
    /// The SMTP submission server.
    pub host: String,
    /// 465 (implicit TLS) unless set.
    #[serde(default = "default_port", skip_serializing_if = "is_default_port")]
    pub port: u16,
    /// `tls` (implicit), `starttls`, or `none` (loopback hosts only, for
    /// a local relay or a test stand-in). Unset: `starttls` on port 587,
    /// else `tls`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security: Option<EmailSecurity>,
    /// The login name, or `username_env` to read it from the environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username_env: Option<String>,
    /// The environment variable holding the password; never the password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_env: Option<String>,
    /// The `From` address, such as `Vulcan <vulcan@notify.example.org>`.
    pub from: String,
    #[serde(
        default = "default_timeout_seconds",
        skip_serializing_if = "is_default_timeout_seconds"
    )]
    pub timeout_seconds: u64,
}

const fn default_port() -> u16 {
    DEFAULT_PORT
}
#[allow(clippy::trivially_copy_pass_by_ref)] // serde skip_serializing_if requires &Self.
const fn is_default_port(port: &u16) -> bool {
    *port == DEFAULT_PORT
}
const fn default_timeout_seconds() -> u64 {
    DEFAULT_TIMEOUT_SECONDS
}
#[allow(clippy::trivially_copy_pass_by_ref)] // serde skip_serializing_if requires &Self.
const fn is_default_timeout_seconds(value: &u64) -> bool {
    *value == DEFAULT_TIMEOUT_SECONDS
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmailSecurity {
    Tls,
    Starttls,
    None,
}

impl EmailSecurity {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tls => "tls",
            Self::Starttls => "starttls",
            Self::None => "none",
        }
    }
}

impl EmailChannelConfig {
    /// The security in effect: as set, else by port.
    #[must_use]
    pub fn effective_security(&self) -> EmailSecurity {
        self.security.unwrap_or(if self.port == 587 {
            EmailSecurity::Starttls
        } else {
            EmailSecurity::Tls
        })
    }

    /// Problems that stop the channel before it connects: a `From` that is
    /// not an address, `none` security off loopback, a username or password
    /// variable that is unset.
    pub fn check(&self) -> Result<(), DeliveryError> {
        self.validate().map_err(DeliveryError::Configuration)?;
        self.credentials().map(|_| ())
    }

    /// The checks that need no environment, run when `daemon.toml` loads:
    /// a host, a `From` address, `none` security only on loopback, and
    /// variable names (never values) for the credentials.
    pub fn validate(&self) -> Result<(), String> {
        if self.host.trim().is_empty() || self.host.chars().any(char::is_whitespace) {
            return Err(format!("`host = \"{}\"` is not a host name", self.host));
        }
        self.sender_mailbox()
            .map_err(|error| error.message().to_string())?;
        if self.effective_security() == EmailSecurity::None && !is_loopback(&self.host) {
            return Err(format!(
                "`security = \"none\"` is allowed only for a loopback host, not `{}`",
                self.host
            ));
        }
        if self.username.is_some() && self.username_env.is_some() {
            return Err("set `username` or `username_env`, not both".to_string());
        }
        for (key, variable) in [
            ("username_env", &self.username_env),
            ("password_env", &self.password_env),
        ] {
            if let Some(variable) = variable {
                if variable.is_empty()
                    || !variable
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                {
                    return Err(format!(
                        "`{key} = \"{variable}\"` must name an environment variable"
                    ));
                }
            }
        }
        Ok(())
    }

    fn sender_mailbox(&self) -> Result<Mailbox, DeliveryError> {
        self.from.parse::<Mailbox>().map_err(|error| {
            DeliveryError::Configuration(format!(
                "`from = \"{}\"` is not an address: {error}",
                self.from
            ))
        })
    }

    /// The domain of the `From` address, for `Message-ID`s.
    #[must_use]
    pub fn from_domain(&self) -> String {
        self.sender_mailbox().map_or_else(
            |_| "vulcan.invalid".to_string(),
            |mailbox| mailbox.email.domain().to_string(),
        )
    }

    fn credentials(&self) -> Result<Option<Credentials>, DeliveryError> {
        let username = match (&self.username, &self.username_env) {
            (_, Some(variable)) => Some(env_value(variable, "username_env")?),
            (Some(username), None) => Some(username.clone()),
            (None, None) => None,
        };
        let password = self
            .password_env
            .as_deref()
            .map(|variable| env_value(variable, "password_env"))
            .transpose()?;
        match (username, password) {
            (Some(username), Some(password)) => Ok(Some(Credentials::new(username, password))),
            (None, None) => Ok(None),
            (Some(_), None) => Err(DeliveryError::Configuration(
                "a username is set but no `password_env`".to_string(),
            )),
            (None, Some(_)) => Err(DeliveryError::Configuration(
                "`password_env` is set but no `username` or `username_env`".to_string(),
            )),
        }
    }

    fn transport(&self) -> Result<SmtpTransport, DeliveryError> {
        self.check()?;
        let builder = match self.effective_security() {
            EmailSecurity::Tls => SmtpTransport::relay(&self.host),
            EmailSecurity::Starttls => SmtpTransport::starttls_relay(&self.host),
            EmailSecurity::None => Ok(SmtpTransport::builder_dangerous(&self.host)),
        }
        .map_err(|error| DeliveryError::Configuration(format!("SMTP TLS setup: {error}")))?
        .port(self.port)
        .timeout(Some(Duration::from_secs(
            self.timeout_seconds.clamp(1, 300),
        )));
        Ok(match self.credentials()? {
            Some(credentials) => builder.credentials(credentials),
            None => builder,
        }
        .build())
    }
}

fn env_value(variable: &str, key: &str) -> Result<String, DeliveryError> {
    std::env::var(variable)
        .ok()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            DeliveryError::Configuration(format!(
                "`{key}` names `{variable}`, which is not set in the daemon's environment"
            ))
        })
}

fn is_loopback(host: &str) -> bool {
    host == "localhost"
        || host
            .trim_matches(|ch| ch == '[' || ch == ']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

/// Sends through one SMTP account.
pub struct EmailChannel {
    config: EmailChannelConfig,
}

impl EmailChannel {
    #[must_use]
    pub fn new(config: EmailChannelConfig) -> Self {
        Self { config }
    }

    /// Connects and logs in without sending, for `vulcan notify status
    /// --probe`.
    pub fn probe(&self) -> Result<(), DeliveryError> {
        match self.config.transport()?.test_connection() {
            Ok(true) => Ok(()),
            Ok(false) => Err(DeliveryError::Retryable(format!(
                "{}:{} did not answer",
                self.config.host, self.config.port
            ))),
            Err(error) => Err(classify(&error)),
        }
    }

    fn message(
        &self,
        rendered: &Rendered<'_>,
        content: EmailContent,
    ) -> Result<Message, DeliveryError> {
        let to = rendered.recipient.parse::<Mailbox>().map_err(|error| {
            DeliveryError::Configuration(format!(
                "`{}` is not an address: {error}",
                rendered.recipient
            ))
        })?;
        let mut builder = Message::builder()
            .from(self.config.sender_mailbox()?)
            .to(to)
            .subject(content.subject)
            .message_id(Some(content.message_id));
        if let Some(root) = content.in_reply_to {
            builder = builder.in_reply_to(root.clone()).references(root);
        }
        for (name, value) in content.headers {
            let name = match name.as_str() {
                "X-Vulcan-Kind" => HeaderName::new_from_ascii_str("X-Vulcan-Kind"),
                "X-Vulcan-Level" => HeaderName::new_from_ascii_str("X-Vulcan-Level"),
                "X-Vulcan-Vault" => HeaderName::new_from_ascii_str("X-Vulcan-Vault"),
                "List-Id" => HeaderName::new_from_ascii_str("List-Id"),
                _ => continue,
            };
            builder = builder.raw_header(HeaderValue::new(name, value));
        }
        builder
            .multipart(MultiPart::alternative_plain_html(
                content.text,
                content.html,
            ))
            .map_err(|error| DeliveryError::Configuration(format!("building the mail: {error}")))
    }
}

impl NotifyChannel for EmailChannel {
    fn name(&self) -> &'static str {
        "email"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }

    fn send(&self, rendered: &Rendered<'_>) -> Result<ChannelRef, DeliveryError> {
        let content = render_email(rendered, &self.config.from_domain());
        let message_id = content.message_id.clone();
        let message = self.message(rendered, content)?;
        self.config
            .transport()?
            .send(&message)
            .map(|_| ChannelRef(message_id))
            .map_err(|error| classify(&error))
    }

    /// A sent mail cannot be taken back.
    fn clear(&self, _reference: &ChannelRef) -> Result<(), DeliveryError> {
        Ok(())
    }
}

/// A permanent SMTP answer (5xx: bad login, unknown recipient) is a
/// configuration error; everything else (4xx, the network, TLS) is retried.
fn classify(error: &lettre::transport::smtp::Error) -> DeliveryError {
    let message = format!("SMTP: {error}");
    if error.is_permanent() {
        DeliveryError::Configuration(message)
    } else {
        DeliveryError::Retryable(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::{Notification, NotificationDetail, NotificationKind, NotificationLevel};
    use vulcan_test_support::smtp::SmtpStandIn;

    fn config(port: u16, password_env: &str) -> EmailChannelConfig {
        toml::from_str(&format!(
            r#"
            host = "127.0.0.1"
            port = {port}
            security = "none"
            username = "vulcan"
            password_env = "{password_env}"
            from = "Vulcan <vulcan@notify.example.org>"
            timeout_seconds = 5
            "#
        ))
        .expect("config parses")
    }

    fn record() -> Notification {
        Notification::new(
            NotificationKind::Sync,
            NotificationLevel::Alert,
            "eric",
            "grimoire",
            "sync:1",
            "Branch paused",
            "The branch could not take upstream commits.",
        )
        .linking(Some("https://hub.example/app/grimoire/".to_string()))
        .settling("problem-1")
    }

    fn rendered<'a>(record: &'a Notification, recipient: &'a str) -> Rendered<'a> {
        Rendered {
            notification: record,
            detail: NotificationDetail::Full,
            quiet: false,
            recipient,
            follows_thread: false,
            actions: &[],
            fallback: false,
        }
    }

    /// A fresh password for the stand-in, never a literal.
    fn test_password() -> String {
        ulid::Ulid::new().to_string()
    }

    #[test]
    fn mails_go_out_through_the_stand_in_with_headers_and_both_parts() {
        let password = test_password();
        let server = SmtpStandIn::start("vulcan", &password);
        std::env::set_var("VULCAN_TEST_SMTP_PASSWORD_OK", &password);
        let channel = EmailChannel::new(config(server.port, "VULCAN_TEST_SMTP_PASSWORD_OK"));
        channel.probe().expect("login works");
        let record = record();
        let reference = channel
            .send(&rendered(&record, "eric@example.org"))
            .expect("sent");
        let mails = server.mails();
        assert_eq!(mails.len(), 1);
        let mail = &mails[0];
        assert_eq!(mail.from, "vulcan@notify.example.org");
        assert_eq!(mail.to, ["eric@example.org"]);
        assert_eq!(mail.user.as_deref(), Some("vulcan"));
        assert!(mail.data.contains(&format!("Message-ID: {}", reference.0)));
        // The middle dot is RFC 2047-encoded.
        assert!(mail
            .data
            .contains("Subject: [urgent] Sync: Branch paused =?utf-8?b?wrc=?= grimoire"));
        assert!(mail.data.contains("X-Vulcan-Kind: sync"));
        assert!(mail.data.contains("List-Id: <sync.grimoire.vulcan>"));
        assert!(mail.data.contains("multipart/alternative"));
        assert!(mail.data.contains("text/html"));
    }

    #[test]
    fn bad_logins_and_rejected_recipients_are_configuration_errors() {
        let password = test_password();
        let server = SmtpStandIn::start("vulcan", &password);
        std::env::set_var("VULCAN_TEST_SMTP_PASSWORD_BAD", test_password());
        let channel = EmailChannel::new(config(server.port, "VULCAN_TEST_SMTP_PASSWORD_BAD"));
        let record = record();
        let error = channel
            .send(&rendered(&record, "eric@example.org"))
            .expect_err("login fails");
        assert!(!error.is_retryable(), "{error}");
        std::env::set_var("VULCAN_TEST_SMTP_PASSWORD_GOOD", &password);
        let channel = EmailChannel::new(config(server.port, "VULCAN_TEST_SMTP_PASSWORD_GOOD"));
        let error = channel
            .send(&rendered(&record, "reject@example.org"))
            .expect_err("recipient refused");
        assert!(!error.is_retryable(), "{error}");
        let error = channel
            .send(&rendered(&record, "busy@example.org"))
            .expect_err("recipient deferred");
        assert!(error.is_retryable(), "{error}");
        assert!(server.mails().is_empty());
    }

    #[test]
    fn configuration_is_checked_before_connecting() {
        let mut unset = config(1, "VULCAN_TEST_SMTP_PASSWORD_UNSET");
        assert!(matches!(
            unset.check(),
            Err(DeliveryError::Configuration(_))
        ));
        unset.host = "smtp.example.org".to_string();
        std::env::set_var("VULCAN_TEST_SMTP_PASSWORD_SET", test_password());
        unset.password_env = Some("VULCAN_TEST_SMTP_PASSWORD_SET".to_string());
        let error = unset.check().expect_err("plain off loopback");
        assert!(error.message().contains("loopback"));
        let submission: EmailChannelConfig = toml::from_str(
            r#"
            host = "mail.example.org"
            port = 587
            from = "vulcan@example.org"
            "#,
        )
        .expect("parses");
        assert_eq!(submission.effective_security(), EmailSecurity::Starttls);
        let implicit: EmailChannelConfig = toml::from_str(
            r#"
            host = "mail.example.org"
            from = "vulcan@example.org"
            "#,
        )
        .expect("parses");
        assert_eq!(
            (implicit.port, implicit.effective_security()),
            (465, EmailSecurity::Tls)
        );
        assert_eq!(implicit.from_domain(), "example.org");
        assert!(toml::from_str::<EmailChannelConfig>(
            "host = \"h\"\nfrom = \"a@b.c\"\npassword = \"inline\"\n"
        )
        .is_err());
        let mut named = implicit.clone();
        named.password_env = Some("not a name".to_string());
        assert!(named.validate().is_err());
        named.password_env = Some("VULCAN_SMTP_PASSWORD".to_string());
        named.username = Some("vulcan".to_string());
        assert!(named.validate().is_ok());
        named.username_env = Some("VULCAN_SMTP_USER".to_string());
        assert!(named.validate().is_err());
    }
}
