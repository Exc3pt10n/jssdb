//! Sending a message by mail or to a channel in Teams.

use crate::connect::Trust;
use crate::tls;
use lettre::message::{Mailbox, header::ContentType};
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Certificate, Tls, TlsParameters};
use lettre::transport::smtp::extension::ClientId;
use lettre::{Message, SmtpTransport, Transport};
use serde_json::json;
use std::time::Duration;

/// Nobody waits for a message, but a run could fail meanwhile.
const PATIENCE: Duration = Duration::from_secs(30);

/// How a message reaches people. Has no `Debug`, so that nothing shows the secrets.
#[derive(Clone, PartialEq)]
pub enum Way {
    Mail(Mail),
    /// The address of a webhook. Whoever knows it can write to the channel.
    Teams(String),
}

#[derive(Clone, PartialEq)]
pub struct Mail {
    /// Such as `smtp://NUTZER@SERVER:587`.
    pub address: String,
    pub password: Option<String>,
    pub from: String,
    pub to: Vec<String>,
    pub trust: Trust,
}

/// What people get to read.
#[derive(Clone, Debug, PartialEq)]
pub struct Letter {
    pub title: String,
    pub lines: Vec<String>,
}

/// The address of a mail server, taken apart.
struct Server<'a> {
    user: Option<&'a str>,
    host: &'a str,
    port: u16,
    /// Encrypted from the first byte on, not only after asking for it.
    wrapped: bool,
}

fn server(address: &str) -> Result<Server<'_>, String> {
    let wrong = || format!("'{address}' ist keine Adresse wie smtp://NUTZER@SERVER:587");
    let (wrapped, rest) = match address.split_once("://").ok_or_else(wrong)? {
        ("smtp", r) => (false, r),
        ("smtps", r) => (true, r),
        _ => return Err(wrong()),
    };
    // The name of a user is often an address itself.
    let (user, at) = rest.rsplit_once('@').map_or((None, rest), |(u, a)| (Some(u), a));
    let (host, port) = match at.split_once(':') {
        Some((h, p)) => (h, p.parse().map_err(|_| wrong())?),
        None => (at, if wrapped { 465 } else { 587 }),
    };
    if host.is_empty() || !host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-')) || user == Some("") {
        return Err(wrong());
    }
    Ok(Server { user, host, port, wrapped })
}

fn is_here(host: &str) -> bool {
    ["127.0.0.1", "localhost"].contains(&host)
}

fn mailbox(address: &str) -> Result<Mailbox, String> {
    address.trim().parse().map_err(|_| format!("'{address}' ist keine Mailadresse"))
}

impl Mail {
    /// Whether the server wants a password.
    pub fn has_user(&self) -> Result<bool, String> {
        Ok(server(&self.address)?.user.is_some())
    }

    /// Everything that can be told without the server.
    pub fn check(&self) -> Result<(), String> {
        let s = server(&self.address)?;
        if self.trust == Trust::Unencrypted && s.wrapped {
            return Err("smtps:// ist immer verschlüsselt, --unverschluesselt passt nur zu smtp://".into());
        }
        if self.trust == Trust::Unencrypted && s.user.is_some() && !is_here(s.host) {
            return Err("unverschlüsselt könnte jemand das Passwort mitlesen. Ohne --unverschluesselt geht es, oder ohne NUTZER@ in der Adresse".into());
        }
        if self.to.is_empty() {
            return Err("es fehlt, an wen die Mail geht: --an NAME@FIRMA.DE".into());
        }
        self.to.iter().chain([&self.from]).try_for_each(|a| mailbox(a).map(|_| ()))
    }

    fn send(&self, letter: &Letter) -> Result<(), String> {
        let s = server(&self.address)?;
        let failed = |e: lettre::transport::smtp::Error| format!("{}:{}: {}", s.host, s.port, reasons(&e));
        let mut mail = Message::builder().from(mailbox(&self.from)?).subject(&letter.title);
        for to in &self.to {
            mail = mail.to(mailbox(to)?);
        }
        // Other programs do not answer it with a note that somebody is on holiday.
        let mail = mail.raw_header(automatic()).header(ContentType::TEXT_PLAIN).body(letter.lines.join("\r\n")).map_err(|e| e.to_string())?;
        let mut parameters = TlsParameters::builder(s.host.into());
        if let Trust::Authority(pem) = &self.trust {
            parameters = parameters.add_root_certificate(Certificate::from_pem(pem.as_bytes()).map_err(failed)?);
        }
        let parameters = parameters.build_rustls().map_err(failed)?;
        let mut to = SmtpTransport::builder_dangerous(s.host).port(s.port).timeout(Some(PATIENCE)).hello_name(ClientId::Domain(computer()));
        to = to.tls(match self.trust {
            Trust::Unencrypted => Tls::None,
            _ if s.wrapped => Tls::Wrapper(parameters),
            _ => Tls::Required(parameters),
        });
        if let Some(user) = s.user {
            to = to.credentials(Credentials::new(user.into(), self.password.clone().unwrap_or_default()));
        }
        to.build().send(&mail).map(|_| ()).map_err(failed)
    }
}

fn automatic() -> lettre::message::header::HeaderValue {
    use lettre::message::header::{HeaderName, HeaderValue};
    HeaderValue::new(HeaderName::new_from_ascii_str("Auto-Submitted"), "auto-generated".into())
}

/// An error with what caused it.
fn reasons(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut next = e.source();
    while let Some(e) = next {
        let text = e.to_string();
        if !out.contains(&text) {
            out += &format!(": {text}");
        }
        next = e.source();
    }
    out
}

/// The name of this computer. A test and a live server can have the same project.
pub fn computer() -> String {
    let name = std::env::var("COMPUTERNAME").ok().or_else(|| std::fs::read_to_string("/proc/sys/kernel/hostname").ok());
    let name = name.or_else(|| std::env::var("HOSTNAME").ok()).unwrap_or_default();
    let name: String = name.trim().chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-')).collect();
    if name.is_empty() { "localhost".into() } else { name }
}

/// Whether this can be the address of a webhook.
pub fn check_webhook(url: &str) -> Result<(), String> {
    let host = |rest: &str| rest.split(['/', ':', '?']).next().unwrap_or("").to_string();
    match url.split_once("://") {
        Some(("https", rest)) if !host(rest).is_empty() => Ok(()),
        Some(("http", rest)) if is_here(&host(rest)) => Ok(()),
        // It is a secret, so the message does not repeat it.
        _ => Err("die Adresse des Webhooks muss mit https:// beginnen".into()),
    }
}

/// An "Adaptive Card", which workflows in Teams take since the old connectors are gone. Plain
/// pieces of text, because in others `_` and `*` have a meaning.
fn card(letter: &Letter) -> String {
    let text = |t: &str, bold: bool| json!({
        "type": "RichTextBlock",
        "inlines": [{"type": "TextRun", "text": if t.is_empty() { " " } else { t }, "weight": if bold { "Bolder" } else { "Default" }}],
    });
    let body: Vec<_> = [text(&letter.title, true)].into_iter().chain(letter.lines.iter().map(|l| text(l, false))).collect();
    json!({
        "type": "message",
        "attachments": [{
            "contentType": "application/vnd.microsoft.card.adaptive",
            "content": {"$schema": "http://adaptivecards.io/schemas/adaptive-card.json", "type": "AdaptiveCard", "version": "1.2", "body": body},
        }],
    }).to_string()
}

fn to_teams(url: &str, letter: &Letter) -> Result<(), String> {
    use ureq::tls::{RootCerts, TlsConfig};
    tls::install();
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(PATIENCE))
        .max_redirects(0)
        .http_status_as_error(false)
        .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build());
    // The proxy of the company does not lead back to this computer.
    let config = if url.starts_with("http://") { config.proxy(None) } else { config };
    let done = ureq::Agent::new_with_config(config.build()).post(url).header("Content-Type", "application/json").send(card(letter));
    match done {
        Ok(a) if a.status().is_success() => Ok(()),
        Ok(a) => Err(format!("der Webhook antwortet mit {}", a.status())),
        Err(e) => Err(format!("der Webhook ist nicht zu erreichen: {}", reasons(&e).replace(url, "..."))),
    }
}

impl Way {
    pub fn send(&self, letter: &Letter) -> Result<(), String> {
        match self {
            Way::Mail(m) => m.send(letter),
            Way::Teams(url) => to_teams(url, letter),
        }
    }

    /// Without secrets.
    pub fn show(&self) -> String {
        match self {
            Way::Mail(m) => format!("Mail an {}, über {}, von {}{}", m.to.join(", "), m.address, m.from, m.trust.shown()),
            Way::Teams(_) => "Teams".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_taken_apart() {
        let s = server("smtp://lader@firma.de@mail.firma.de").unwrap();
        assert_eq!((s.user, s.host, s.port, s.wrapped), (Some("lader@firma.de"), "mail.firma.de", 587, false));
        let s = server("smtps://mail.firma.de").unwrap();
        assert_eq!((s.user, s.port, s.wrapped), (None, 465, true));
        for wrong in ["mail.firma.de", "http://a", "smtp://", "smtp://@a", "smtp://a:x", "smtp://a/b"] {
            assert!(server(wrong).is_err(), "{wrong}");
        }
        let mail = |address: &str, trust| Mail { address: address.into(), password: None, from: "a@b.de".into(), to: vec!["c@d.de".into()], trust };
        assert!(mail("smtp://u@mail.firma.de", Trust::Unencrypted).check().unwrap_err().contains("mitlesen"));
        assert!(mail("smtp://mail.firma.de:25", Trust::Unencrypted).check().is_ok());
        assert!(mail("smtps://mail.firma.de", Trust::Unencrypted).check().is_err());
        assert!(check_webhook("https://prod-1.westeurope.logic.azure.com:443/workflows/x?sig=y").is_ok());
        for wrong in ["http://firma.de/x", "https://", "firma.de", "http://localhost.firma.de/"] {
            assert!(check_webhook(wrong).is_err(), "{wrong}");
        }
    }
}
