use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::mpsc;
use serde::{Deserialize, Serialize};

use crate::store::AuthType;
use crate::commands::tunnel_utils::{JumpHostParams, open_jump_channel};
use crate::commands::logging::{SessionLogParams, SessionLogger};

/// Shared map of session_id -> input sender
type SshSessions = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<SshInput>>>>;

lazy_static::lazy_static! {
    static ref SESSIONS: SshSessions = Arc::new(Mutex::new(HashMap::new()));
}

#[derive(Debug)]
enum SshInput {
    Data(String),
    Resize { cols: u16, rows: u16 },
    Disconnect,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshConnectParams {
    pub session_id: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth_type: AuthType,
    pub credential_ref: Option<String>,
    pub private_key_path: Option<String>,
    pub private_key_passphrase: Option<String>,
    pub keepalive_interval: Option<u32>, // seconds; None = disabled
    pub connect_timeout: Option<u32>,    // seconds; None = no timeout
    pub initial_cols: Option<u16>,
    pub initial_rows: Option<u16>,
    pub startup_commands: Option<String>,
    pub jump_host_params: Option<JumpHostParams>,
    pub logging: Option<SessionLogParams>,
    #[serde(default)]
    pub allow_legacy_crypto: bool,
}

/// Emitted to frontend for terminal output
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SshOutputEvent {
    session_id: String,
    data: String,
}

/// Emitted when connection status changes
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SshStatusEvent {
    session_id: String,
    status: String, // "connected" | "closed" | "error"
    message: Option<String>,
}

#[tauri::command]
pub async fn ssh_connect(app: AppHandle, params: SshConnectParams) -> std::result::Result<(), String> {
    let (input_tx, mut input_rx) = mpsc::unbounded_channel::<SshInput>();

    {
        let mut sessions = SESSIONS.lock().unwrap();
        sessions.insert(params.session_id.clone(), input_tx);
    }

    let session_id = params.session_id.clone();
    let app_clone = app.clone();

    tokio::spawn(async move {
        // Emit connecting status
        let _ = app_clone.emit("ssh-status", SshStatusEvent {
            session_id: session_id.clone(),
            status: "connecting".into(),
            message: None,
        });

        // Set up session logging if the frontend resolved it on for this connection.
        // Failures here never affect the SSH session — we log and carry on unlogged.
        let logger: Option<Arc<SessionLogger>> = match &params.logging {
            Some(log_params) => match app_clone.path().app_data_dir() {
                Ok(dir) => match SessionLogger::start(
                    &params.session_id,
                    &params.host,
                    params.port,
                    &params.username,
                    dir.join("session-logs"),
                    log_params.clone(),
                ) {
                    Ok(l) => Some(Arc::new(l)),
                    Err(e) => {
                        log::warn!("could not start session logger: {e}");
                        None
                    }
                },
                Err(e) => {
                    log::warn!("no app data dir for session logging: {e}");
                    None
                }
            },
            None => None,
        };

        match run_ssh_session(&app_clone, &params, &mut input_rx, logger.clone()).await {
            Ok(true) => {
                // Graceful exit — user typed `exit` (channel_eof fired)
                let _ = app_clone.emit("ssh-status", SshStatusEvent {
                    session_id: session_id.clone(),
                    status: "closed".into(),
                    message: None,
                });
            }
            Ok(false) => {
                // Frontend-initiated disconnect — frontend already handling teardown
            }
            Err(e) => {
                let _ = app_clone.emit("ssh-status", SshStatusEvent {
                    session_id: session_id.clone(),
                    status: "error".into(),
                    message: Some(e),
                });
            }
        }

        // Finalize the session log (write final note, delete raw). No-op if unlogged.
        if let Some(l) = &logger {
            l.finalize().await;
        }

        // Cleanup
        let mut sessions = SESSIONS.lock().unwrap();
        sessions.remove(&session_id);
    });

    Ok(())
}

/// Algorithms to offer, strongest first. With `allow_legacy`, include the SHA-1 KEX
/// algorithms, ssh-rsa host keys and CBC ciphers needed for legacy devices (Cisco
/// switches etc.). Modern servers negotiate the strongest mutually-supported algorithm,
/// so adding these is safe when explicitly opted in.
pub(crate) fn preferred(allow_legacy: bool) -> russh::Preferred {
    use russh::keys::{Algorithm, EcdsaCurve, HashAlg};
    use russh::{cipher, kex, mac, Preferred};

    let mut kex = vec![
        kex::CURVE25519,
        kex::CURVE25519_PRE_RFC_8731,
        kex::DH_G16_SHA512,
        kex::DH_G14_SHA256,
        kex::EXTENSION_SUPPORT_AS_CLIENT,
        kex::EXTENSION_SUPPORT_AS_SERVER,
        kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT,
        kex::EXTENSION_OPENSSH_STRICT_KEX_AS_SERVER,
    ];
    let mut key = vec![
        Algorithm::Ed25519,
        Algorithm::Ecdsa { curve: EcdsaCurve::NistP256 },
        Algorithm::Ecdsa { curve: EcdsaCurve::NistP521 },
        Algorithm::Rsa { hash: Some(HashAlg::Sha256) },
        Algorithm::Rsa { hash: Some(HashAlg::Sha512) },
    ];
    let mut cipher = vec![
        cipher::CHACHA20_POLY1305,
        cipher::AES_256_GCM,
        cipher::AES_256_CTR,
        cipher::AES_192_CTR,
        cipher::AES_128_CTR,
    ];
    if allow_legacy {
        kex.extend([kex::DH_G14_SHA1, kex::DH_G1_SHA1]);
        key.push(Algorithm::Rsa { hash: None });
        cipher.extend([cipher::AES_256_CBC, cipher::AES_192_CBC, cipher::AES_128_CBC]);
    }
    Preferred {
        kex: Cow::Owned(kex),
        key: Cow::Owned(key),
        cipher: Cow::Owned(cipher),
        // Listed in full because russh's own default leaves out the SHA-1 MACs, which
        // are the only ones some older servers have.
        mac: Cow::Borrowed(&[
            mac::HMAC_SHA512_ETM,
            mac::HMAC_SHA256_ETM,
            mac::HMAC_SHA512,
            mac::HMAC_SHA256,
            mac::HMAC_SHA1_ETM,
            mac::HMAC_SHA1,
        ]),
        ..Preferred::DEFAULT
    }
}

/// Log in with a password, however the server wants to be given it.
async fn password_login<H: russh::client::Handler>(
    session: &mut russh::client::Handle<H>,
    username: &str,
    pw: &str,
) -> std::result::Result<bool, String> {
    use russh::client::KeyboardInteractiveAuthResponse as Response;

    // Step 1: try "none" auth. OpenSSH always does this first; some devices
    // (e.g. switches with no local password configured) accept it outright.
    let none_result = session
        .authenticate_none(username)
        .await
        .map_err(|e| format!("Auth failed: {}", e))?;
    if none_result.success() {
        ssh_log("Auth succeeded via none");
        return Ok(true);
    }

    // Step 2: password auth. For Ubuntu+PAM servers that respond with
    // INFO_REQUEST instead of SUCCESS/FAILURE, russh responds to the
    // prompt inline using the stored password (see vendor/russh patch).
    let pw_result = session
        .authenticate_password(username, pw)
        .await
        .map_err(|e| format!("Auth failed: {}", e))?;
    if pw_result.success() {
        return Ok(true);
    }

    // Step 3: keyboard-interactive fallback for servers that only
    // advertise keyboard-interactive (not password) method.
    let mut ki = session
        .authenticate_keyboard_interactive_start(username, None)
        .await
        .map_err(|e| format!("Auth failed: {}", e))?;
    loop {
        match ki {
            Response::Success => return Ok(true),
            Response::Failure { .. } => return Ok(false),
            Response::InfoRequest { prompts, .. } => {
                let responses: Vec<String> = prompts
                    .iter()
                    .enumerate()
                    .map(|(i, _)| if i == 0 { pw.to_string() } else { String::new() })
                    .collect();
                ki = session
                    .authenticate_keyboard_interactive_respond(responses)
                    .await
                    .map_err(|e| format!("Auth failed: {}", e))?;
            }
        }
    }
}

/// Log in with a private key file.
pub(crate) async fn key_login<H: russh::client::Handler>(
    session: &mut russh::client::Handle<H>,
    username: &str,
    path: &str,
    passphrase: Option<&str>,
) -> std::result::Result<bool, String> {
    use russh::keys::{load_secret_key, HashAlg, PrivateKeyWithHashAlg};

    let key = load_secret_key(path, passphrase).map_err(|e| format!("Key load failed: {}", e))?;
    // Only RSA keys use the hash. A server that doesn't say what it accepts gets SHA-256.
    let hash = if key.algorithm().is_rsa() {
        session
            .best_supported_rsa_hash()
            .await
            .map_err(|e| format!("Key auth failed: {}", e))?
            .unwrap_or(Some(HashAlg::Sha256))
    } else {
        None
    };
    session
        .authenticate_publickey(username, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
        .await
        .map(|r| r.success())
        .map_err(|e| format!("Key auth failed: {}", e))
}

/// Process input from the frontend until the server sends EOF (true) or the user
/// disconnects (false).
async fn pump(
    channel: russh::Channel<russh::client::Msg>,
    input_rx: &mut mpsc::UnboundedReceiver<SshInput>,
    close_rx: &mut mpsc::UnboundedReceiver<()>,
) -> std::result::Result<bool, String> {
    let (mut output, input) = channel.split();
    let send = async {
        loop {
            match input_rx.recv().await {
                Some(SshInput::Data(data)) => {
                    input.data(data.as_bytes())
                        .await
                        .map_err(|e| format!("Send failed: {}", e))?;
                }
                Some(SshInput::Resize { cols, rows }) => {
                    input.window_change(cols as u32, rows as u32, 0, 0)
                        .await
                        .map_err(|e| format!("Resize failed: {}", e))?;
                }
                Some(SshInput::Disconnect) | None => {
                    let _ = input.eof().await;
                    return Ok(false);
                }
            }
        }
    };
    // Output reaches the terminal through the handler, but russh also queues it here
    // and only lets the server send more as it is read. Left unread, a session
    // freezes for good after about 2 MB of output. It is read alongside sending, not
    // between sends: a large paste waits for the server, which may be waiting for us.
    let drain = async {
        while output.wait().await.is_some() {}
        std::future::pending::<()>().await
    };
    tokio::select! {
        result = send => result,
        _ = drain => unreachable!(),
        _ = close_rx.recv() => Ok(true),
    }
}

async fn run_ssh_session(
    app: &AppHandle,
    params: &SshConnectParams,
    input_rx: &mut mpsc::UnboundedReceiver<SshInput>,
    logger: Option<Arc<SessionLogger>>,
) -> std::result::Result<bool, String> {
    use russh::{client, keys::PublicKeyOrCertificate, ChannelId, ChannelMsg};

    let keepalive = params.keepalive_interval
        .filter(|&s| s > 0)
        .map(|s| std::time::Duration::from_secs(s.into()));

    let mut config = client::Config::default();
    config.inactivity_timeout = Some(std::time::Duration::from_secs(3600));
    config.keepalive_interval = keepalive;
    config.keepalive_max = 3;
    config.preferred = preferred(params.allow_legacy_crypto);
    let config = Arc::new(config);

    let session_id = params.session_id.clone();
    let app_emit = app.clone();

    let (close_tx, mut close_rx) = mpsc::unbounded_channel::<()>();

    struct ClientHandler {
        host: String,
        session_id: String,
        app: AppHandle,
        close_tx: mpsc::UnboundedSender<()>,
        logger: Option<Arc<SessionLogger>>,
    }

    impl client::Handler for ClientHandler {
        type Error = russh::Error;

        async fn check_server_key(
            &mut self,
            server_public_key: &PublicKeyOrCertificate,
        ) -> std::result::Result<bool, Self::Error> {
            // Certificates are never offered, so a server has no reason to send one.
            let PublicKeyOrCertificate::PublicKey { key, .. } = server_public_key else {
                return Ok(false);
            };
            let fp = crate::commands::known_hosts::fingerprint(key);
            match crate::commands::known_hosts::check_or_store(&self.host, &fp) {
                Ok(trusted) => Ok(trusted),
                Err(msg) => {
                    let _ = self.app.emit("ssh-status", SshStatusEvent {
                        session_id: self.session_id.clone(),
                        status: "error".into(),
                        message: Some(msg),
                    });
                    Ok(false)
                }
            }
        }

        async fn data(
            &mut self,
            _channel: ChannelId,
            data: &[u8],
            _session: &mut client::Session,
        ) -> std::result::Result<(), Self::Error> {
            let text = String::from_utf8_lossy(data).to_string();
            let _ = self.app.emit("ssh-output", SshOutputEvent {
                session_id: self.session_id.clone(),
                data: text,
            });
            if let Some(l) = &self.logger {
                l.append(data);
            }
            Ok(())
        }

        async fn channel_eof(
            &mut self,
            _channel: ChannelId,
            _session: &mut client::Session,
        ) -> std::result::Result<(), Self::Error> {
            let _ = self.close_tx.send(());
            Ok(())
        }
    }

    let handler = ClientHandler {
        host: params.host.clone(),
        session_id: session_id.clone(),
        app: app_emit,
        close_tx,
        logger: logger.clone(),
    };

    ssh_log(&format!(
        "Connecting to {}:{} user={} auth={:?} timeout={:?}s",
        params.host, params.port, params.username, params.auth_type, params.connect_timeout
    ));

    let connect_result = if let Some(ref jump) = params.jump_host_params {
        let stream = open_jump_channel(app, jump, &params.host, params.port)
            .await
            .map_err(|e| format!("Jump host error: {e}"))?;
        if let Some(secs) = params.connect_timeout.filter(|&s| s > 0) {
            tokio::time::timeout(
                std::time::Duration::from_secs(secs.into()),
                client::connect_stream(config, stream, handler),
            )
            .await
            .map_err(|_| format!("Connection timed out after {}s", secs))?
            .map_err(|e| format!("Connection failed: {e}"))
        } else {
            client::connect_stream(config, stream, handler)
                .await
                .map_err(|e| format!("Connection failed: {e}"))
        }
    } else {
        let dial = crate::commands::tailscale::dial_host(app, &params.host, params.port).await;
        let addr = format!("{}:{}", dial, params.port);
        let result = if let Some(secs) = params.connect_timeout.filter(|&s| s > 0) {
            tokio::time::timeout(
                std::time::Duration::from_secs(secs.into()),
                client::connect(config, addr, handler),
            )
            .await
            .map_err(|_| format!("Connection timed out after {}s", secs))
            .and_then(|r| r.map_err(|e| format!("Connection failed: {e}")))
        } else {
            client::connect(config, addr, handler)
                .await
                .map_err(|e| format!("Connection failed: {e}"))
        };
        match result {
            Err(e) => Err(crate::commands::tailscale::explain(app, &params.host, e).await),
            connected => connected,
        }
    };

    if let Err(ref e) = connect_result {
        ssh_log(&format!("Connect error for {}:{} — {}", params.host, params.port, e));
    }
    let mut session = connect_result?;

    // Fetch stored password upfront — needed for both auth and startup command tokens.
    let stored_pw = match &params.auth_type {
        AuthType::Password => match params.credential_ref.as_deref() {
            Some(ref_key) => crate::commands::credentials::get_credential_async(ref_key)
                .await
                .unwrap_or_else(|e| {
                    ssh_log(&format!("credential fetch failed: {}", e));
                    String::new()
                }),
            None => String::new(),
        },
        _ => String::new(),
    };

    // Register the password as a literal secret so the session logger masks
    // exact occurrences (e.g. when the remote echoes the typed password).
    if let Some(ref logger) = logger {
        logger.add_literal_secret(stored_pw.clone());
    }
    crate::commands::session_restore::register_secret(&stored_pw);

    // Authenticate
    let authenticated = match &params.auth_type {
        AuthType::Password => {
            let pw = &stored_pw;

            ssh_log(&format!(
                "credential_ref={:?} found={}",
                params.credential_ref.as_deref().unwrap_or("(none)"),
                !pw.is_empty(),
            ));

            password_login(&mut session, &params.username, pw).await?
        }
        AuthType::PublicKey => {
            let key_path = params.private_key_path.as_deref()
                .ok_or("No private key path provided")?;
            let passphrase = params.private_key_passphrase.as_deref();
            key_login(&mut session, &params.username, key_path, passphrase).await?
        }
        AuthType::Agent => {
            return Err("SSH agent auth not yet implemented".into());
        }
    };

    if !authenticated {
        ssh_log(&format!("Auth rejected for {}:{} user={}", params.host, params.port, params.username));
        return Err("Authentication rejected by server".into());
    }

    ssh_log(&format!("Authenticated OK for {}:{} user={}", params.host, params.port, params.username));

    // Open a PTY channel
    let mut channel = session.channel_open_session()
        .await
        .map_err(|e| format!("Channel open failed: {}", e))?;

    channel.request_pty(
        true,
        "xterm-256color",
        params.initial_cols.unwrap_or(80) as u32,
        params.initial_rows.unwrap_or(24) as u32,
        0, 0,
        &[],
    ).await.map_err(|e| format!("PTY request failed: {}", e))?;

    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => break,
            Some(ChannelMsg::Failure) => return Err("Server refused PTY allocation".into()),
            None => return Err("Channel closed during PTY setup".into()),
            _ => {}
        }
    }

    channel.request_shell(true)
        .await
        .map_err(|e| format!("Shell request failed: {}", e))?;

    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => break,
            Some(ChannelMsg::Failure) => return Err("Server refused shell request".into()),
            None => return Err("Channel closed during shell setup".into()),
            _ => {}
        }
    }

    // Emit connected
    let _ = app.emit("ssh-status", SshStatusEvent {
        session_id: session_id.clone(),
        status: "connected".into(),
        message: None,
    });

    // Send startup commands after a brief delay to let the shell initialize.
    // Use \r alone (not \r\n) — that is the exact byte xterm.js sends for Enter,
    // and it is what the remote PTY line discipline expects to trigger execution.
    // Supports {username} and {password} tokens, replaced with the stored credentials.
    // Useful for devices that require a second shell-level login after SSH auth (e.g.
    // switches that accept "none" SSH auth then prompt for credentials in the CLI).
    if let Some(ref cmds) = params.startup_commands {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        for cmd in cmds.lines() {
            let cmd = cmd.trim()
                .replace("{username}", &params.username)
                .replace("{password}", &stored_pw);
            if !cmd.is_empty() {
                channel.data(format!("{}\r", cmd).as_bytes())
                    .await
                    .map_err(|e| format!("Startup command failed: {}", e))?;
                // Small gap between lines so the remote shell can process each entry.
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
    }

    pump(channel, input_rx, &mut close_rx).await
}

#[tauri::command]
pub async fn ssh_send_input(session_id: String, data: String) -> std::result::Result<(), String> {
    let sessions = SESSIONS.lock().unwrap();
    if let Some(tx) = sessions.get(&session_id) {
        tx.send(SshInput::Data(data)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub async fn ssh_resize(session_id: String, cols: u16, rows: u16) -> std::result::Result<(), String> {
    let sessions = SESSIONS.lock().unwrap();
    if let Some(tx) = sessions.get(&session_id) {
        tx.send(SshInput::Resize { cols, rows }).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub async fn ssh_disconnect(session_id: String) -> std::result::Result<(), String> {
    let sessions = SESSIONS.lock().unwrap();
    if let Some(tx) = sessions.get(&session_id) {
        let _ = tx.send(SshInput::Disconnect);
    }
    Ok(())
}

fn ssh_log(msg: &str) {
    log::info!("[ssh] {msg}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::keys::{Algorithm, EcdsaCurve, PrivateKey, PublicKeyOrCertificate};
    use russh::server::{self, Auth, Msg, Response, Session};
    use russh::{client, cipher, kex, mac, Channel, ChannelId, ChannelMsg, MethodSet, Preferred};
    use std::time::Duration;

    const PASSWORD: &str = "correct horse";

    #[derive(Clone, Copy, PartialEq)]
    enum Login {
        /// Takes the password, but lists no methods when refusing "none" (Cisco IOS).
        NoMethodsListed,
        /// Answers a password request with a prompt (Ubuntu with PAM).
        PromptsForPassword,
        /// Offers only keyboard-interactive.
        KeyboardInteractive,
        PublicKey,
        /// Takes the password, then sends all input back, reading no more until it has.
        Echo,
    }

    struct Server(Login);

    fn refuse(methods: Option<MethodSet>) -> Auth {
        Auth::Reject { proceed_with_methods: methods, partial_success: false }
    }

    fn prompt() -> Auth {
        Auth::Partial {
            name: "".into(),
            instructions: "".into(),
            prompts: vec![("Password: ".into(), false)].into(),
        }
    }

    impl server::Handler for Server {
        type Error = russh::Error;

        async fn auth_none(&mut self, _: &str) -> Result<Auth, Self::Error> {
            Ok(refuse((self.0 == Login::NoMethodsListed).then(MethodSet::empty)))
        }

        async fn auth_password(&mut self, _: &str, password: &str) -> Result<Auth, Self::Error> {
            Ok(match self.0 {
                Login::NoMethodsListed | Login::Echo if password == PASSWORD => Auth::Accept,
                Login::PromptsForPassword => prompt(),
                _ => refuse(None),
            })
        }

        async fn auth_keyboard_interactive<'a>(
            &'a mut self,
            _: &str,
            _: &str,
            response: Option<Response<'a>>,
        ) -> Result<Auth, Self::Error> {
            Ok(match response {
                None => prompt(),
                Some(mut answers) => {
                    if answers.next().as_deref() == Some(PASSWORD.as_bytes()) {
                        Auth::Accept
                    } else {
                        refuse(None)
                    }
                }
            })
        }

        async fn auth_publickey(
            &mut self,
            _: &str,
            _: server::VerifiedPublicKey<'_>,
        ) -> Result<Auth, Self::Error> {
            Ok(if self.0 == Login::PublicKey { Auth::Accept } else { refuse(None) })
        }

        async fn channel_open_session(
            &mut self,
            mut channel: Channel<Msg>,
            reply: server::ChannelOpenHandle,
            _: &mut Session,
        ) -> Result<(), Self::Error> {
            reply.accept().await;
            if self.0 == Login::Echo {
                tokio::spawn(async move {
                    let mut left = CHUNKS * CHUNK_SIZE;
                    while left > 0 {
                        if let Some(ChannelMsg::Data { data }) = channel.wait().await {
                            left -= data.len();
                            channel.data(&data[..]).await.unwrap();
                        }
                    }
                    channel.eof().await.unwrap();
                });
            }
            Ok(())
        }

        /// Unless it echoes, any input makes the server print a lot and then hang up.
        async fn data(
            &mut self,
            channel: ChannelId,
            _: &[u8],
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            if self.0 == Login::Echo {
                return Ok(());
            }
            let handle = session.handle();
            tokio::spawn(async move {
                for _ in 0..CHUNKS {
                    handle.data(channel, vec![b'x'; CHUNK_SIZE]).await.unwrap();
                }
                handle.eof(channel).await.unwrap();
            });
            Ok(())
        }
    }

    /// Together, more than the receive windows of both sides (2 MB each).
    const CHUNKS: usize = 500;
    const CHUNK_SIZE: usize = 16 * 1024;

    struct Client {
        received: Arc<Mutex<usize>>,
        close_tx: mpsc::UnboundedSender<()>,
    }

    impl client::Handler for Client {
        type Error = russh::Error;

        async fn check_server_key(&mut self, _: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
            Ok(true)
        }

        async fn data(&mut self, _: ChannelId, data: &[u8], _: &mut client::Session) -> Result<(), Self::Error> {
            *self.received.lock().unwrap() += data.len();
            Ok(())
        }

        async fn channel_eof(&mut self, _: ChannelId, _: &mut client::Session) -> Result<(), Self::Error> {
            let _ = self.close_tx.send(());
            Ok(())
        }
    }

    struct Connection {
        session: client::Handle<Client>,
        received: Arc<Mutex<usize>>,
        close_rx: mpsc::UnboundedReceiver<()>,
    }

    async fn connect(login: Login, server: Preferred, key: PrivateKey, legacy: bool) -> Result<Connection, russh::Error> {
        let mut config = server::Config::default();
        config.keys = vec![key];
        config.preferred = server;
        config.auth_rejection_time = Duration::ZERO;
        // Holds a whole test's traffic: russh doesn't read while it waits to write.
        let (near, far) = tokio::io::duplex(1 << 24);
        tokio::spawn(async move {
            if let Ok(running) = server::run_stream(Arc::new(config), far, Server(login)).await {
                let _ = running.await;
            }
        });
        let mut config = client::Config::default();
        config.preferred = preferred(legacy);
        let received = Arc::new(Mutex::new(0));
        let (close_tx, close_rx) = mpsc::unbounded_channel();
        let client = Client { received: received.clone(), close_tx };
        let session = client::connect_stream(Arc::new(config), near, client).await?;
        Ok(Connection { session, received, close_rx })
    }

    fn key(algorithm: Algorithm) -> PrivateKey {
        PrivateKey::random(&mut rand_core(), algorithm).unwrap()
    }

    fn rand_core() -> impl russh::keys::ssh_key::rand_core::CryptoRng {
        russh::keys::key::safe_rng()
    }

    async fn modern(login: Login) -> Connection {
        connect(login, Preferred::DEFAULT, key(Algorithm::Ed25519), false).await.unwrap()
    }

    /// A login that goes wrong tends to hang rather than fail.
    async fn within<T>(f: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(20), f).await.expect("timed out")
    }

    #[tokio::test]
    async fn password_login_handles_each_kind_of_server() {
        for login in [Login::NoMethodsListed, Login::PromptsForPassword, Login::KeyboardInteractive] {
            let mut c = modern(login).await;
            assert_eq!(within(password_login(&mut c.session, "u", PASSWORD)).await, Ok(true));
            let mut c = modern(login).await;
            assert_eq!(within(password_login(&mut c.session, "u", "wrong")).await, Ok(false));
        }
    }

    #[tokio::test]
    async fn key_login_works_for_rsa_and_ed25519() {
        for algorithm in [Algorithm::Ed25519, Algorithm::Rsa { hash: None }] {
            let path = std::env::temp_dir().join(format!("slimrdm-key-{}", uuid::Uuid::new_v4()));
            let pem = key(algorithm).to_openssh(russh::keys::ssh_key::LineEnding::LF).unwrap();
            std::fs::write(&path, pem.as_bytes()).unwrap();
            let mut c = modern(Login::PublicKey).await;
            let result = within(key_login(&mut c.session, "u", path.to_str().unwrap(), None)).await;
            std::fs::remove_file(&path).unwrap();
            assert_eq!(result, Ok(true));
        }
    }

    #[tokio::test]
    async fn legacy_devices_connect_only_when_opted_in() {
        let old = || Preferred {
            kex: vec![kex::DH_G1_SHA1].into(),
            key: vec![Algorithm::Rsa { hash: None }].into(),
            cipher: vec![cipher::AES_128_CBC].into(),
            mac: vec![mac::HMAC_SHA1].into(),
            ..Preferred::DEFAULT
        };
        let rsa = || key(Algorithm::Rsa { hash: None });
        assert!(within(connect(Login::PublicKey, old(), rsa(), true)).await.is_ok());
        assert!(within(connect(Login::PublicKey, old(), rsa(), false)).await.is_err());
    }

    #[tokio::test]
    async fn sha1_macs_are_still_offered_by_default() {
        let server = Preferred {
            cipher: vec![cipher::AES_256_CTR].into(),
            mac: vec![mac::HMAC_SHA1].into(),
            ..Preferred::DEFAULT
        };
        let ecdsa = key(Algorithm::Ecdsa { curve: EcdsaCurve::NistP256 });
        assert!(within(connect(Login::PublicKey, server, ecdsa, false)).await.is_ok());
    }

    /// russh stops extending the server's window while the channel is not being read.
    #[tokio::test]
    async fn long_output_does_not_stall_the_session() {
        let mut c = modern(Login::NoMethodsListed).await;
        assert_eq!(within(password_login(&mut c.session, "u", PASSWORD)).await, Ok(true));
        let channel = c.session.channel_open_session().await.unwrap();
        let (input_tx, mut input_rx) = mpsc::unbounded_channel();
        input_tx.send(SshInput::Data("go\r".into())).unwrap();
        let ended = within(pump(channel, &mut input_rx, &mut c.close_rx)).await;
        assert_eq!(ended, Ok(true));
        assert_eq!(*c.received.lock().unwrap(), CHUNKS * CHUNK_SIZE);
    }

    /// The server stops taking input once its echo has filled our receive window.
    #[tokio::test]
    async fn a_large_paste_that_is_echoed_does_not_stall_the_session() {
        let mut c = modern(Login::Echo).await;
        assert_eq!(within(password_login(&mut c.session, "u", PASSWORD)).await, Ok(true));
        let channel = c.session.channel_open_session().await.unwrap();
        let (input_tx, mut input_rx) = mpsc::unbounded_channel();
        input_tx.send(SshInput::Data("x".repeat(CHUNKS * CHUNK_SIZE))).unwrap();
        let ended = within(pump(channel, &mut input_rx, &mut c.close_rx)).await;
        assert_eq!(ended, Ok(true));
        assert_eq!(*c.received.lock().unwrap(), CHUNKS * CHUNK_SIZE);
    }

    /// Expected value from `ssh-keygen -lf`, without its `SHA256:` prefix.
    #[test]
    fn host_fingerprints_keep_the_stored_format() {
        let key = russh::keys::PublicKey::from_openssh(TEST_KEY).unwrap();
        assert_eq!(crate::commands::known_hosts::fingerprint(&key), TEST_FINGERPRINT);
    }

    const TEST_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOZDRsf8rdjWlcESvYOrm7cn2yo7zzAwUQOhg5KJcrQI";
    const TEST_FINGERPRINT: &str = "qShgrJbUSWIazRQH4nOp/6g+0Zo93nat02JGPFX7TNY";
}
