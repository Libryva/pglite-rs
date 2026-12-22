pub(crate) mod scram;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::net::UnixStream;

use crate::db::{Backend, ListenerMap, PGlite};
use crate::error::Error;
use crate::gateway::scram::ScramCredentials;
use futures::lock::Mutex;

#[derive(Clone)]
pub(crate) struct GatewayDb {
    pub(crate) backend: Backend,
    pub(crate) tx_lock: Arc<Mutex<()>>,
    pub(crate) listeners: Arc<std::sync::Mutex<ListenerMap>>,
}

pub(crate) enum AuthMode<'a> {
    Trust,
    Scram(&'a ScramCredentials),
}

pub(crate) trait GatewayStream: Read + Write {
    fn set_read_timeout_opt(&self, timeout: Option<Duration>) -> std::io::Result<()>;
}

impl GatewayStream for TcpStream {
    fn set_read_timeout_opt(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        self.set_read_timeout(timeout)
    }
}

#[cfg(unix)]
impl GatewayStream for UnixStream {
    fn set_read_timeout_opt(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        self.set_read_timeout(timeout)
    }
}

pub(crate) struct TcpGateway {
    stop: Arc<AtomicBool>,
    addr: std::net::SocketAddr,
    uri: String,
    doorman: Option<JoinHandle<()>>,
}

impl TcpGateway {
    pub(crate) fn uri(&self) -> &str {
        &self.uri
    }

    fn stop_doorman(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.doorman.take() {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !handle.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for TcpGateway {
    fn drop(&mut self) {
        self.stop_doorman();
    }
}

impl PGlite {
    pub(crate) async fn start_tcp_gateway(&self) -> Result<TcpGateway, Error> {
        let (server_version, user, database) = self.gateway_identity().await?;

        let password = scram::generate_password()?;
        let credentials = Arc::new(ScramCredentials::new(&user, password.as_bytes())?);
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let addr = listener.local_addr()?;
        let uri = format!(
            "postgresql://{user}:{password}@127.0.0.1:{}/{database}",
            addr.port()
        );

        let stop = Arc::new(AtomicBool::new(false));
        let (backend, tx_lock, listeners) = self.gateway_parts();
        let db = GatewayDb {
            backend,
            tx_lock,
            listeners,
        };
        let doorman_stop = stop.clone();
        let doorman = std::thread::Builder::new()
            .name("pglite-tcp-gateway".into())
            .spawn(move || {
                tcp_doorman_loop(db, listener, doorman_stop, server_version, credentials)
            })
            .map_err(Error::Io)?;

        Ok(TcpGateway {
            stop,
            addr,
            uri,
            doorman: Some(doorman),
        })
    }
}

fn tcp_doorman_loop(
    db: GatewayDb,
    listener: TcpListener,
    stop: Arc<AtomicBool>,
    server_version: String,
    credentials: Arc<ScramCredentials>,
) {
    while !stop.load(Ordering::SeqCst) {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let _ = stream.set_nodelay(true);
        let _ = serve_client(
            &db,
            stream,
            &stop,
            &server_version,
            AuthMode::Scram(&credentials),
        );
    }
}

pub(crate) fn serve_client<S: GatewayStream>(
    db: &GatewayDb,
    mut stream: S,
    stop: &AtomicBool,
    server_version: &str,
    auth: AuthMode,
) -> Result<(), Error> {
    let startup_user = read_startup(&mut stream)?;
    match &auth {
        AuthMode::Trust => {}
        AuthMode::Scram(credentials) => {
            scram_exchange(&mut stream, credentials, startup_user.as_deref())?
        }
    }
    let mut prelude = authentication_ok();
    prelude.extend_from_slice(&parameter_status_reply(server_version));
    stream.write_all(&prelude).map_err(Error::Io)?;
    stream
        .set_read_timeout_opt(Some(Duration::from_millis(200)))
        .map_err(Error::Io)?;

    let mut pending: Vec<u8> = Vec::new();
    loop {
        let mut tag = [0u8; 1];
        match stream.read_exact(&mut tag) {
            Ok(()) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                if stop.load(Ordering::SeqCst) {
                    return Ok(());
                }
                continue;
            }
            Err(_) => return Ok(()),
        }
        if tag[0] == b'X' {
            return Ok(());
        }
        let mut len_buf = [0u8; 4];
        stream.read_exact(&mut len_buf).map_err(Error::Io)?;
        let len = u32::from_be_bytes(len_buf) as usize;
        if !(4..=64 * 1024 * 1024).contains(&len) {
            return Err(Error::Protocol(format!("invalid message length {len}")));
        }
        let mut frame = vec![0u8; len - 4];
        stream.read_exact(&mut frame).map_err(Error::Io)?;
        pending.push(tag[0]);
        pending.extend_from_slice(&len_buf);
        pending.extend_from_slice(&frame);

        if !matches!(tag[0], b'Q' | b'F' | b'S' | b'c' | b'f') {
            continue;
        }
        let batch = std::mem::take(&mut pending);
        let response = futures::executor::block_on(async {
            let _guard = db.tx_lock.lock().await;
            db.backend.roundtrip(batch).await
        })?;
        PGlite::dispatch_notifications_to(&db.listeners, &response);
        stream
            .write_all(&filter_response(&response))
            .map_err(Error::Io)?;
    }
}

fn authentication_ok() -> Vec<u8> {
    let mut out = Vec::with_capacity(9);
    out.push(b'R');
    out.extend_from_slice(&8u32.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out
}

fn parameter_status_reply(server_version: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for (key, value) in [
        ("server_version", server_version),
        ("server_encoding", "UTF8"),
        ("client_encoding", "UTF8"),
        ("standard_conforming_strings", "on"),
        ("integer_datetimes", "on"),
        ("DateStyle", "ISO, MDY"),
        ("TimeZone", "UTC"),
        ("is_superuser", "on"),
    ] {
        out.push(b'S');
        let len = 4 + key.len() + 1 + value.len() + 1;
        out.extend_from_slice(&(len as u32).to_be_bytes());
        out.extend_from_slice(key.as_bytes());
        out.push(0);
        out.extend_from_slice(value.as_bytes());
        out.push(0);
    }
    out.push(b'K');
    out.extend_from_slice(&12u32.to_be_bytes());
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.push(b'Z');
    out.extend_from_slice(&5u32.to_be_bytes());
    out.push(b'I');
    out
}

fn filter_response(response: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(response.len());
    let mut offset = 0;
    let mut last_kept = 0u8;
    while offset + 5 <= response.len() {
        let tag = response[offset];
        let Some(len_bytes) = response.get(offset + 1..offset + 5) else {
            break;
        };
        let len =
            u32::from_be_bytes([len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3]]) as usize;
        let end = (offset + 1 + len.max(4)).min(response.len());
        if !(tag == b'A' || (tag == b'Z' && last_kept == b'Z')) {
            out.extend_from_slice(&response[offset..end]);
            last_kept = tag;
        }
        offset = end;
    }
    out
}

fn read_startup<S: Read + Write>(stream: &mut S) -> Result<Option<String>, Error> {
    loop {
        let mut len_buf = [0u8; 4];
        stream.read_exact(&mut len_buf).map_err(Error::Io)?;
        let len = u32::from_be_bytes(len_buf) as usize;
        if !(8..=10_000).contains(&len) {
            return Err(Error::Protocol(format!("invalid startup length {len}")));
        }
        let mut body = vec![0u8; len - 4];
        stream.read_exact(&mut body).map_err(Error::Io)?;
        let code = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
        match code {
            80877103 | 80877104 => stream.write_all(b"N").map_err(Error::Io)?,
            196608 => return Ok(startup_user(&body[4..])),
            other => return Err(Error::Protocol(format!("unsupported startup code {other}"))),
        }
    }
}

fn startup_user(params: &[u8]) -> Option<String> {
    let mut fields = params.split(|b| *b == 0);
    while let (Some(key), Some(value)) = (fields.next(), fields.next()) {
        if key.is_empty() {
            break;
        }
        if key == b"user" {
            return Some(String::from_utf8_lossy(value).into_owned());
        }
    }
    None
}

fn write_frame<S: Write>(stream: &mut S, tag: u8, body: &[u8]) -> Result<(), Error> {
    let mut frame = Vec::with_capacity(5 + body.len());
    frame.push(tag);
    frame.extend_from_slice(&((body.len() + 4) as u32).to_be_bytes());
    frame.extend_from_slice(body);
    stream.write_all(&frame).map_err(Error::Io)
}

fn read_frame<S: Read>(stream: &mut S) -> Result<(u8, Vec<u8>), Error> {
    let mut header = [0u8; 5];
    stream.read_exact(&mut header).map_err(Error::Io)?;
    let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
    if !(4..=16 * 1024 * 1024).contains(&len) {
        return Err(Error::Protocol(format!("invalid message length {len}")));
    }
    let mut body = vec![0u8; len - 4];
    stream.read_exact(&mut body).map_err(Error::Io)?;
    Ok((header[0], body))
}

fn error_response(sqlstate: &str, message: &str) -> Vec<u8> {
    let mut body = Vec::new();
    for (field, value) in [
        (b'S', "FATAL"),
        (b'V', "FATAL"),
        (b'C', sqlstate),
        (b'M', message),
    ] {
        body.push(field);
        body.extend_from_slice(value.as_bytes());
        body.push(0);
    }
    body.push(0);
    let mut frame = Vec::with_capacity(5 + body.len());
    frame.push(b'E');
    frame.extend_from_slice(&((body.len() + 4) as u32).to_be_bytes());
    frame.extend_from_slice(&body);
    frame
}

fn scram_exchange<S: GatewayStream>(
    stream: &mut S,
    credentials: &ScramCredentials,
    startup_user: Option<&str>,
) -> Result<(), Error> {
    let fail = |stream: &mut S, message: &str| -> Error {
        let _ = stream.write_all(&error_response("28000", message));
        Error::Protocol(message.to_string())
    };

    if startup_user != Some(credentials.username()) {
        return Err(fail(stream, "startup user does not match gateway user"));
    }

    let mut sasl_body = Vec::new();
    sasl_body.extend_from_slice(&10u32.to_be_bytes());
    sasl_body.extend_from_slice(b"SCRAM-SHA-256\0\0");
    write_frame(stream, b'R', &sasl_body)?;

    let (tag, body) = match read_frame(stream) {
        Ok(frame) => frame,
        Err(e) => return Err(fail(stream, &e.to_string())),
    };
    if tag != b'p' {
        return Err(fail(stream, "expected SASLInitialResponse"));
    }
    let Some(mech_end) = body.iter().position(|b| *b == 0) else {
        return Err(fail(stream, "malformed SASLInitialResponse"));
    };
    if &body[..mech_end] != b"SCRAM-SHA-256" {
        return Err(fail(stream, "unsupported SASL mechanism"));
    }
    let rest = &body[mech_end + 1..];
    if rest.len() < 4 {
        return Err(fail(stream, "malformed SASLInitialResponse"));
    }
    let initial_len = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
    let initial = &rest[4..];
    if initial.len() < initial_len {
        return Err(fail(stream, "truncated client-first-message"));
    }
    let client_first = match std::str::from_utf8(&initial[..initial_len]) {
        Ok(text) => text,
        Err(_) => return Err(fail(stream, "client-first-message is not UTF-8")),
    };
    let Some(bare) = split_client_first_bare(client_first) else {
        return Err(fail(stream, "malformed client-first-message"));
    };
    let Some(client_nonce) = scram::parse_attribute(bare, "r=") else {
        return Err(fail(stream, "client-first-message lacks nonce"));
    };
    let (server_first, full_nonce) = match credentials.server_first(client_nonce) {
        Ok(pair) => pair,
        Err(e) => return Err(fail(stream, &e.to_string())),
    };

    let mut continue_body = Vec::new();
    continue_body.extend_from_slice(&11u32.to_be_bytes());
    continue_body.extend_from_slice(server_first.as_bytes());
    write_frame(stream, b'R', &continue_body)?;

    let (tag, body) = match read_frame(stream) {
        Ok(frame) => frame,
        Err(e) => return Err(fail(stream, &e.to_string())),
    };
    if tag != b'p' {
        return Err(fail(stream, "expected SASLResponse"));
    }
    let client_final = match std::str::from_utf8(&body) {
        Ok(text) => text,
        Err(_) => return Err(fail(stream, "client-final-message is not UTF-8")),
    };
    let server_final =
        match credentials.verify_client_final(bare, &server_first, &full_nonce, client_final) {
            Ok(final_message) => final_message,
            Err(e) => return Err(fail(stream, &e.to_string())),
        };

    let mut final_body = Vec::new();
    final_body.extend_from_slice(&12u32.to_be_bytes());
    final_body.extend_from_slice(server_final.as_bytes());
    write_frame(stream, b'R', &final_body)?;
    Ok(())
}

fn split_client_first_bare(client_first: &str) -> Option<&str> {
    let mut commas = 0;
    for (index, ch) in client_first.char_indices() {
        if ch == ',' {
            commas += 1;
            if commas == 2 {
                return Some(&client_first[index + 1..]);
            }
        }
    }
    None
}
