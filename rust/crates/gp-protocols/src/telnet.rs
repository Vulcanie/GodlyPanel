//! Telnet console client: the Rust port of `src/server/services/telnetClient.js`.
//!
//! Used for 7 Days to Die's admin console. The console is a plain Telnet socket,
//! not RCON. It prints a banner and its own log lines all the time, and never goes
//! quiet. So the client does not wait for the output to stop. It closes the
//! connection a fixed time after the command was sent, and then picks the
//! command's answer out of everything printed with [`clean_telnet_output`].

use std::io;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{sleep_until, timeout, Instant};

/// How long to wait before the command is sent, when the console has printed
/// nothing yet. Some servers only print once they hear from us.
const CONNECT_SEND_DELAY: Duration = Duration::from_millis(1500);
/// How long to wait after a password prompt before the command is sent.
const AFTER_PROMPT_DELAY: Duration = Duration::from_millis(300);

/// Timing and login options for [`send_telnet_command`].
#[derive(Clone, Debug)]
pub struct TelnetOptions {
    /// Overall limit. The exchange always ends by this time.
    pub max: Duration,
    /// How long to keep listening after the command is sent, then the connection is closed.
    pub after_send: Duration,
    /// Answer a password prompt with this. Without one, a prompt is ignored.
    pub password: Option<String>,
}

impl Default for TelnetOptions {
    fn default() -> Self {
        TelnetOptions {
            max: Duration::from_millis(8000),
            after_send: Duration::from_millis(2500),
            password: None,
        }
    }
}

/// Pick a command's answer out of everything the console printed.
///
/// The answer comes right after a line containing `Executing command '<command>'`.
/// Log lines (they start with a timestamp), the "From:" lines and stack-trace
/// lines that some log entries carry are left out, as are blank lines. Returns
/// an empty string if the command never shows up in the output.
pub fn clean_telnet_output(text: &str, command: &str) -> String {
    let marker = format!("Executing command '{command}'");
    let lines: Vec<&str> = text.lines().collect();
    let Some(at) = lines.iter().position(|line| line.contains(&marker)) else {
        return String::new();
    };
    let mut answer: Vec<&str> = Vec::new();
    for line in &lines[at + 1..] {
        if is_timestamped_log_line(line) || line.starts_with("From: ") || is_stack_trace_line(line)
        {
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        answer.push(line.trim_end());
    }
    answer.join("\n")
}

/// True for log lines that start with a timestamp such as `2024-01-31T12:00:00`.
fn is_timestamped_log_line(line: &str) -> bool {
    let b = line.as_bytes();
    // Shape: dddd-dd-ddT
    b.len() >= 11
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && b[10] == b'T'
}

/// True for stack-trace-looking lines: `Name:Name (` such as `Mod.Class:Method (`.
/// The character sets are the ones the Node regex allows.
fn is_stack_trace_line(line: &str) -> bool {
    // First part: letters, digits and _ . ` (no colon), then one colon.
    let first_ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '`');
    // Second part: letters, digits and _ < > . `, then " (".
    let second_ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '<' | '>' | '.' | '`');

    let Some(colon) = line.find(':') else {
        return false;
    };
    let (head, rest) = line.split_at(colon);
    if head.is_empty() || !head.chars().all(first_ok) {
        return false;
    }
    let rest = &rest[1..];
    let name_len = rest.chars().take_while(|&c| second_ok(c)).count();
    if name_len == 0 {
        return false;
    }
    rest[name_len..].starts_with(" (")
}

/// Send one command over a Telnet console and return everything it printed.
///
/// The output is returned raw. Use [`clean_telnet_output`] to pick the answer
/// out of it. Timing, as in the Node client:
///
/// * The command is sent 1.5 s after connecting, or 300 ms after a password prompt
///   when a password is set (whichever comes first). A console that prints nothing
///   until spoken to still gets the command.
/// * When a prompt appears and a password is set, the password is written.
///   Each chunk of output that still contains the prompt text writes it again,
///   until the command is sent. This is how the Node client behaves.
/// * The connection is closed `after_send` after the command, or at `max`, whichever comes first.
///
/// An error is returned if the console cannot be reached or drops the connection
/// before the command was sent. If the overall limit runs out while connecting,
/// the result is an empty string, as in the Node client.
pub async fn send_telnet_command(
    host: &str,
    port: u16,
    command: &str,
    opts: &TelnetOptions,
) -> io::Result<String> {
    let overall = Instant::now() + opts.max;

    let connect = TcpStream::connect((host, port));
    let mut stream = match timeout(opts.max, connect).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(err)) => return Err(unreachable_error(port, &err)),
        Err(_) => return Ok(String::new()),
    };

    let mut output: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut sent = false;
    // The earliest moment the command should go out, if it is not sent yet.
    let mut send_at: Option<Instant> = Some(Instant::now() + CONNECT_SEND_DELAY);
    // Set when the command is sent. The connection closes when it passes.
    let mut quiet_at: Option<Instant> = None;
    let mut eof = false;

    loop {
        let now = Instant::now();
        if now >= overall {
            break;
        }
        if quiet_at.is_some_and(|at| now >= at) {
            break;
        }
        if !sent {
            if let Some(at) = send_at {
                if now >= at {
                    sent = true;
                    send_at = None;
                    stream
                        .write_all(format!("{command}\n").as_bytes())
                        .await
                        .map_err(|err| unreachable_error(port, &err))?;
                    quiet_at = Some(Instant::now() + opts.after_send);
                    continue;
                }
            }
        }

        // Sleep until the next timer, or until data arrives.
        let mut wake = overall;
        if let Some(at) = quiet_at {
            wake = wake.min(at);
        }
        if !sent {
            if let Some(at) = send_at {
                wake = wake.min(at);
            }
        }

        tokio::select! {
            _ = sleep_until(wake) => {}
            read = stream.read(&mut chunk), if !eof => {
                let n = read.map_err(|err| unreachable_error(port, &err))?;
                if n == 0 {
                    // The console closed its side. Once the command has gone out
                    // that counts as the end; before, we keep waiting for the timers.
                    eof = true;
                    if sent {
                        break;
                    }
                    continue;
                }
                output.extend_from_slice(&chunk[..n]);

                let prompt = contains_ignore_case(&output, b"password");
                if !sent && prompt {
                    if let Some(password) = &opts.password {
                        stream
                            .write_all(format!("{password}\n").as_bytes())
                            .await
                            .map_err(|err| unreachable_error(port, &err))?;
                    }
                }
                // With a prompt but no password, nothing is scheduled here, and the
                // connect timer above still sends the command.
                if !sent && (!prompt || opts.password.is_some()) {
                    let at = Instant::now() + AFTER_PROMPT_DELAY;
                    // Keep the earlier of the two timers, as the Node client
                    // effectively does by ignoring the later ones.
                    send_at = Some(match send_at {
                        Some(existing) if existing <= at => existing,
                        _ => at,
                    });
                }
            }
        }
    }

    Ok(String::from_utf8_lossy(&output).into_owned())
}

/// True if `haystack` contains `needle`, ignoring ASCII case.
fn contains_ignore_case(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

fn unreachable_error(port: u16, err: &io::Error) -> io::Error {
    io::Error::new(
        err.kind(),
        format!("Couldn't reach the Telnet console on port {port}: {err}"),
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    /// Read bytes up to and including a newline, and return the line without it.
    async fn read_line(sock: &mut TcpStream) -> String {
        let mut line = Vec::new();
        loop {
            let byte = sock.read_u8().await.unwrap();
            if byte == b'\n' {
                break;
            }
            line.push(byte);
        }
        String::from_utf8(line).unwrap()
    }

    /// Fast options for tests: the command goes out at once, and the connection closes soon after.
    fn quick() -> TelnetOptions {
        TelnetOptions {
            max: Duration::from_millis(3000),
            after_send: Duration::from_millis(100),
            password: None,
        }
    }

    /// A fake console on a free port. `script` runs on the first connection and
    /// its return value is handed back to the test.
    async fn fake_console<F, Fut, T>(script: F) -> (u16, JoinHandle<T>)
    where
        F: FnOnce(TcpStream) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = T> + Send,
        T: Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            script(sock).await
        });
        (port, handle)
    }

    #[tokio::test]
    async fn command_arrives_with_its_newline_and_the_answer_comes_back() {
        let (port, received) = fake_console(|mut sock| async move {
            let line = read_line(&mut sock).await;
            sock.write_all(b"Executing command 'lp' by Telnet\r\n  Player 1\r\n")
                .await
                .unwrap();
            line
        })
        .await;

        let output = send_telnet_command("127.0.0.1", port, "lp", &quick())
            .await
            .unwrap();
        assert_eq!(received.await.unwrap(), "lp");
        assert_eq!(clean_telnet_output(&output, "lp"), "  Player 1");
    }

    #[tokio::test]
    async fn password_prompt_is_answered_before_the_command() {
        let (port, received) = fake_console(|mut sock| async move {
            sock.write_all(b"Please enter password:\r\n").await.unwrap();
            let password = read_line(&mut sock).await;
            let command = read_line(&mut sock).await;
            sock.write_all(b"Executing command 'x' by Telnet\r\nanswer\r\n")
                .await
                .unwrap();
            (password, command)
        })
        .await;

        let opts = TelnetOptions {
            password: Some("pw".to_string()),
            ..quick()
        };
        let output = send_telnet_command("127.0.0.1", port, "x", &opts)
            .await
            .unwrap();
        assert_eq!(received.await.unwrap(), ("pw".to_string(), "x".to_string()));
        assert_eq!(clean_telnet_output(&output, "x"), "answer");
    }

    #[tokio::test]
    async fn silent_console_ends_at_the_overall_limit_with_empty_output() {
        let (port, _held) = fake_console(|sock| async move {
            // Accept and hold the connection without printing or reading anything.
            tokio::time::sleep(Duration::from_secs(10)).await;
            drop(sock);
        })
        .await;

        let opts = TelnetOptions {
            max: Duration::from_millis(300),
            ..quick()
        };
        let started = Instant::now();
        let output = send_telnet_command("127.0.0.1", port, "status", &opts)
            .await
            .unwrap();
        assert_eq!(output, "");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn refused_connection_is_an_error() {
        // Bind and drop a listener to get a port nothing is listening on.
        let port = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let err = send_telnet_command("127.0.0.1", port, "lp", &quick())
            .await
            .err()
            .unwrap();
        assert!(err
            .to_string()
            .contains("Couldn't reach the Telnet console"));
    }

    #[test]
    fn clean_keeps_only_the_answer() {
        let text = "Welcome to the console\n\
            2024-01-31T12:00:00 INF something happened\n\
            Executing command 'lp' by Telnet\n\
            From: someone\n\
            Abc:Def (blah)\n\
            \n\
            Day 3, 12 players\n\
            2024-01-31T12:00:01 INF done\n";
        assert_eq!(clean_telnet_output(text, "lp"), "Day 3, 12 players");
    }

    #[test]
    fn clean_is_empty_when_the_command_never_ran() {
        assert_eq!(clean_telnet_output("nothing useful\n", "lp"), "");
    }
}
