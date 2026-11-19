//! Email alerts over SMTP (Node's `notifier.js` `toEmail`, which used nodemailer).
//!
//! `secure` means implicit TLS (port 465 style). Otherwise the connection is plain and upgraded with STARTTLS when the
//! server offers it, as nodemailer does. Auth is used only when a user is set. Every step has a 10 s timeout.

use std::time::Duration;

use lettre::message::header::ContentType;
use lettre::message::Mailbox;
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::transport::smtp::{AsyncSmtpTransport, AsyncSmtpTransportBuilder};
use lettre::{AsyncTransport, Message, Tokio1Executor};

use crate::settings::{Email, Settings};

pub const TIMEOUT: Duration = Duration::from_secs(10);
/// Node's fallback sender when neither `from` nor `user` is set.
pub const DEFAULT_FROM: &str = "godlypanel@localhost";

/// `from`, else `user`, else the default (Node: `email.from || email.user || "godlypanel@localhost"`).
pub fn sender(email: &Email) -> String {
    [&email.from, &email.user]
        .into_iter()
        .find(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| DEFAULT_FROM.to_string())
}

/// The comma-separated `to` list, trimmed, without empty entries.
pub fn recipients(to: &str) -> Vec<&str> {
    to.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

/// Sends a plain-text mail with `title` as the subject and `body` as the text. Errors are text with no password in them.
pub async fn send_mail(settings: &Settings, title: &str, body: &str) -> Result<(), String> {
    let from: Mailbox = sender(&settings.email)
        .parse()
        .map_err(|e| format!("the sender address is not valid: {e}"))?;
    let targets = recipients(&settings.email.to);
    if targets.is_empty() {
        return Err("there is no recipient address".to_string());
    }
    let mut builder = Message::builder().from(from).subject(title);
    for target in targets {
        let mailbox: Mailbox = target
            .parse()
            .map_err(|e| format!("the recipient address {target} is not valid: {e}"))?;
        builder = builder.to(mailbox);
    }
    let message = builder
        .header(ContentType::TEXT_PLAIN)
        .body(body.to_string())
        .map_err(|e| e.to_string())?;
    let transport = transport(settings)?;
    transport
        .send(message)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn transport(settings: &Settings) -> Result<AsyncSmtpTransport<Tokio1Executor>, String> {
    let email = &settings.email;
    let mut builder = if email.secure {
        implicit_tls(&email.host)?
    } else {
        opportunistic_tls(&email.host)?
    };
    builder = builder.port(email.port).timeout(Some(TIMEOUT));
    if !email.user.is_empty() {
        builder = builder.credentials(Credentials::new(
            email.user.clone(),
            settings.smtp_password.clone(),
        ));
    }
    Ok(builder.build())
}

#[cfg(feature = "tls")]
fn implicit_tls(host: &str) -> Result<AsyncSmtpTransportBuilder, String> {
    AsyncSmtpTransport::<Tokio1Executor>::relay(host).map_err(|e| e.to_string())
}

#[cfg(not(feature = "tls"))]
fn implicit_tls(_host: &str) -> Result<AsyncSmtpTransportBuilder, String> {
    Err("TLS is not built into this binary".to_string())
}

#[cfg(feature = "tls")]
fn opportunistic_tls(host: &str) -> Result<AsyncSmtpTransportBuilder, String> {
    let params = TlsParameters::new(host.to_string()).map_err(|e| e.to_string())?;
    Ok(
        AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host)
            .tls(Tls::Opportunistic(params)),
    )
}

#[cfg(not(feature = "tls"))]
fn opportunistic_tls(host: &str) -> Result<AsyncSmtpTransportBuilder, String> {
    Ok(AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(
        host,
    ))
}

#[cfg(test)]
pub(crate) mod testing {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::tcp::OwnedWriteHalf;
    use tokio::net::{TcpListener, TcpStream};

    /// How the fake server behaves.
    #[derive(Clone, Copy, Debug, Default)]
    pub(crate) struct Script {
        /// Advertise `AUTH PLAIN` in EHLO.
        pub auth: bool,
        /// Refuse every recipient with 550.
        pub reject_rcpt: bool,
    }

    /// What the fake server saw in one or more sessions.
    #[derive(Clone, Debug, Default)]
    pub(crate) struct Captured {
        pub commands: Vec<String>,
        pub rcpt: Vec<String>,
        /// The message as sent, lines joined with `\n`, dot-stuffing removed.
        pub data: String,
        /// (user, password) from AUTH PLAIN.
        pub auth: Option<(String, String)>,
    }

    pub(crate) type Mail = Arc<Mutex<Captured>>;

    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts a fake SMTP server on 127.0.0.1 with a random port. Returns the port and what it captured.
    pub(crate) async fn fake_smtp(script: Script) -> (u16, Mail) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mail: Mail = Arc::new(Mutex::new(Captured::default()));
        let shared = mail.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let shared = shared.clone();
                tokio::spawn(async move {
                    let _ = session(stream, script, shared).await;
                });
            }
        });
        (port, mail)
    }

    pub(crate) fn captured(mail: &Mail) -> Captured {
        lock(mail).clone()
    }

    async fn say(write: &mut OwnedWriteHalf, line: &str) -> std::io::Result<()> {
        write.write_all(format!("{line}\r\n").as_bytes()).await
    }

    async fn read_line(
        read: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
    ) -> std::io::Result<Option<String>> {
        let mut line = String::new();
        if read.read_line(&mut line).await? == 0 {
            return Ok(None);
        }
        Ok(Some(line.trim_end_matches(['\r', '\n']).to_string()))
    }

    async fn session(stream: TcpStream, script: Script, mail: Mail) -> std::io::Result<()> {
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        say(&mut write, "220 fake.smtp ESMTP").await?;
        while let Some(line) = read_line(&mut read).await? {
            lock(&mail).commands.push(line.clone());
            let upper = line.to_ascii_uppercase();
            if upper.starts_with("EHLO") || upper.starts_with("HELO") {
                let mut lines = vec!["fake.smtp greets you", "SIZE 10000000", "8BITMIME"];
                if script.auth {
                    lines.push("AUTH PLAIN");
                }
                for (i, text) in lines.iter().enumerate() {
                    let sep = if i + 1 == lines.len() { ' ' } else { '-' };
                    say(&mut write, &format!("250{sep}{text}")).await?;
                }
            } else if upper.starts_with("AUTH PLAIN") {
                let mut encoded = line[10..].trim().to_string();
                if encoded.is_empty() {
                    say(&mut write, "334 ").await?;
                    encoded = read_line(&mut read).await?.unwrap_or_default();
                }
                let decoded = base64_decode(&encoded);
                let parts: Vec<&[u8]> = decoded.split(|b| *b == 0).collect();
                let user =
                    String::from_utf8_lossy(parts.get(1).copied().unwrap_or_default()).into_owned();
                let pass =
                    String::from_utf8_lossy(parts.get(2).copied().unwrap_or_default()).into_owned();
                lock(&mail).auth = Some((user, pass));
                say(&mut write, "235 2.7.0 Authentication successful").await?;
            } else if upper.starts_with("MAIL FROM") {
                say(&mut write, "250 2.1.0 OK").await?;
            } else if upper.starts_with("RCPT TO") {
                if script.reject_rcpt {
                    say(&mut write, "550 5.1.1 no such user here").await?;
                } else {
                    let address = line
                        .split_once(':')
                        .map_or("", |(_, a)| a)
                        .trim()
                        .to_string();
                    lock(&mail).rcpt.push(address);
                    say(&mut write, "250 2.1.5 OK").await?;
                }
            } else if upper == "DATA" {
                say(&mut write, "354 go ahead").await?;
                let mut data = String::new();
                while let Some(body_line) = read_line(&mut read).await? {
                    if body_line == "." {
                        break;
                    }
                    let unstuffed = if body_line.starts_with("..") {
                        &body_line[1..]
                    } else {
                        body_line.as_str()
                    };
                    data.push_str(unstuffed);
                    data.push('\n');
                }
                lock(&mail).data = data;
                say(&mut write, "250 2.0.0 queued").await?;
            } else if upper == "RSET" || upper == "NOOP" {
                say(&mut write, "250 OK").await?;
            } else if upper == "QUIT" {
                say(&mut write, "221 bye").await?;
                return Ok(());
            } else {
                say(&mut write, "502 not implemented").await?;
            }
        }
        Ok(())
    }

    /// Standard base64 (with padding), enough for the fake server to read AUTH PLAIN.
    pub(crate) fn base64_decode(input: &str) -> Vec<u8> {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = Vec::new();
        let mut buffer = 0u32;
        let mut bits = 0u32;
        for byte in input.bytes() {
            let Some(value) = ALPHABET.iter().position(|&c| c == byte) else {
                continue;
            };
            buffer = (buffer << 6) | value as u32;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((buffer >> bits) as u8);
                buffer &= (1 << bits) - 1;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::testing::{base64_decode, captured, fake_smtp, Script};
    use super::*;
    use crate::settings::Settings;

    const PASSWORD: &str = "hunter2-secret-password";

    fn settings(port: u16) -> Settings {
        Settings {
            email: Email {
                enabled: true,
                host: "127.0.0.1".into(),
                port,
                secure: false,
                from: "panel@example.test".into(),
                to: "admin@example.test".into(),
                user: String::new(),
            },
            ..Settings::default()
        }
    }

    #[test]
    fn sender_is_from_then_user_then_the_default() {
        let mut email = settings(25).email;
        assert_eq!(sender(&email), "panel@example.test");
        email.from.clear();
        email.user = "mailer@example.test".into();
        assert_eq!(sender(&email), "mailer@example.test");
        email.user.clear();
        assert_eq!(sender(&email), "godlypanel@localhost");
    }

    #[test]
    fn recipients_split_on_commas_and_drop_blanks() {
        assert_eq!(
            recipients("a@x.test, b@y.test ,, "),
            vec!["a@x.test", "b@y.test"]
        );
        assert!(recipients(" , ").is_empty());
    }

    #[test]
    fn base64_helper_decodes_the_plain_credentials_it_is_given() {
        // "\0user\0pass" in base64.
        assert_eq!(base64_decode("AHVzZXIAcGFzcw=="), b"\0user\0pass".to_vec());
        assert_eq!(base64_decode("aGk="), b"hi".to_vec());
    }

    #[tokio::test]
    async fn sends_the_title_as_subject_and_the_body_as_plain_text() {
        let (port, mail) = fake_smtp(Script::default()).await;
        let mut s = settings(port);
        s.email.from = "panel@example.test".into();
        send_mail(&s, "GodlyPanel: Fake Server", "The server went down.")
            .await
            .unwrap();
        let got = captured(&mail);
        assert!(
            got.data.contains("Subject: GodlyPanel: Fake Server\n"),
            "{}",
            got.data
        );
        assert!(
            got.data.contains("From: panel@example.test\n"),
            "{}",
            got.data
        );
        assert!(
            got.data.contains("To: admin@example.test\n"),
            "{}",
            got.data
        );
        assert!(
            got.data
                .to_ascii_lowercase()
                .contains("content-type: text/plain"),
            "{}",
            got.data
        );
        assert!(got.data.contains("The server went down."), "{}", got.data);
        assert!(
            got.commands
                .iter()
                .any(|c| c == "MAIL FROM:<panel@example.test>"),
            "{:?}",
            got.commands
        );
    }

    #[tokio::test]
    async fn the_envelope_sender_falls_back_to_the_default_when_nothing_is_set() {
        let (port, mail) = fake_smtp(Script::default()).await;
        let mut s = settings(port);
        s.email.from.clear();
        send_mail(&s, "t", "b").await.unwrap();
        assert!(captured(&mail)
            .commands
            .iter()
            .any(|c| c == "MAIL FROM:<godlypanel@localhost>"));
    }

    #[tokio::test]
    async fn every_comma_separated_recipient_gets_a_rcpt() {
        let (port, mail) = fake_smtp(Script::default()).await;
        let mut s = settings(port);
        s.email.to = "a@x.test, b@y.test".into();
        send_mail(&s, "t", "b").await.unwrap();
        assert_eq!(
            captured(&mail).rcpt,
            vec!["<a@x.test>".to_string(), "<b@y.test>".to_string()]
        );
    }

    #[tokio::test]
    async fn auth_is_used_when_a_user_is_set_and_sends_the_password() {
        let (port, mail) = fake_smtp(Script {
            auth: true,
            reject_rcpt: false,
        })
        .await;
        let mut s = settings(port);
        s.email.user = "mailer".into();
        s.smtp_password = PASSWORD.into();
        send_mail(&s, "t", "b").await.unwrap();
        assert_eq!(
            captured(&mail).auth,
            Some(("mailer".to_string(), PASSWORD.to_string()))
        );
    }

    #[tokio::test]
    async fn no_auth_without_a_user_even_if_the_server_offers_it() {
        let (port, mail) = fake_smtp(Script {
            auth: true,
            reject_rcpt: false,
        })
        .await;
        let s = settings(port);
        send_mail(&s, "t", "b").await.unwrap();
        let got = captured(&mail);
        assert_eq!(got.auth, None);
        assert!(!got
            .commands
            .iter()
            .any(|c| c.to_ascii_uppercase().starts_with("AUTH")));
    }

    #[tokio::test]
    async fn a_refused_recipient_is_an_error() {
        let (port, _) = fake_smtp(Script {
            auth: false,
            reject_rcpt: true,
        })
        .await;
        let err = send_mail(&settings(port), "t", "b").await.unwrap_err();
        assert!(!err.is_empty());
    }

    #[tokio::test]
    async fn a_refused_connection_is_an_error_and_the_password_is_not_in_it() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut s = settings(port);
        s.email.user = "mailer".into();
        s.smtp_password = PASSWORD.into();
        let err = send_mail(&s, "t", "b").await.unwrap_err();
        assert!(!err.contains(PASSWORD), "{err}");
    }

    #[tokio::test]
    async fn implicit_tls_against_a_plain_server_fails_instead_of_sending_in_clear() {
        let (port, mail) = fake_smtp(Script::default()).await;
        let mut s = settings(port);
        s.email.secure = true;
        assert!(send_mail(&s, "t", "b").await.is_err());
        assert!(captured(&mail).data.is_empty(), "no message was sent");
    }

    #[tokio::test]
    async fn no_recipient_is_an_error_without_connecting() {
        let mut s = settings(1);
        s.email.to = " , ".into();
        assert_eq!(
            send_mail(&s, "t", "b").await.unwrap_err(),
            "there is no recipient address"
        );
    }

    #[tokio::test]
    async fn an_invalid_sender_is_an_error() {
        let (port, _) = fake_smtp(Script::default()).await;
        let mut s = settings(port);
        s.email.from = "not an address".into();
        assert!(send_mail(&s, "t", "b")
            .await
            .unwrap_err()
            .contains("sender address"));
    }

    #[tokio::test]
    async fn an_invalid_recipient_is_an_error() {
        let (port, _) = fake_smtp(Script::default()).await;
        let mut s = settings(port);
        s.email.to = "admin at nowhere".into();
        assert!(send_mail(&s, "t", "b")
            .await
            .unwrap_err()
            .contains("recipient address"));
    }

    #[tokio::test]
    async fn a_body_line_starting_with_a_dot_arrives_intact() {
        let (port, mail) = fake_smtp(Script::default()).await;
        send_mail(&settings(port), "t", ".hidden line")
            .await
            .unwrap();
        assert!(
            captured(&mail).data.contains(".hidden line"),
            "{:?}",
            captured(&mail).data
        );
    }
}
