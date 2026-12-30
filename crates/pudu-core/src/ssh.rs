//! Sesión SSH interactiva con saltos encadenados y verificación de host key en cada salto.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::keys::ssh_key::{HashAlg, PublicKey};
use russh::keys::{
    Algorithm, PrivateKeyWithHashAlg, PublicKeyOrCertificate, decode_secret_key, load_secret_key,
};
use russh::{ChannelMsg, Disconnect, Preferred, cipher, client, kex, mac};
use tokio::sync::{mpsc, oneshot};
use zeroize::Zeroizing;

use crate::model::{Secret, Target};

#[derive(Debug, thiserror::Error)]
pub enum SshError {
    /// El usuario debe confirmar la huella y reconectar.
    #[error("host desconocido {host}: {fingerprint}")]
    UnknownHost {
        host: String,
        fingerprint: String,
        key: String,
    },
    #[error("¡LA CLAVE DE {host} CAMBIÓ! Nueva huella {fingerprint}. Puede ser una suplantación.")]
    KeyChanged { host: String, fingerprint: String },
    #[error("el servidor rechazó la autenticación de {0}")]
    Auth(String),
    #[error("{0} no tiene contraseña ni clave configurada")]
    NoCredential(String),
    #[error("tiempo de espera agotado al conectar con {0}")]
    Timeout(String),
    #[error("{0}")]
    Command(String),
    #[error("no se pudo conectar: {0}")]
    Network(String),
    #[error("se perdió la conexión")]
    Lost,
    /// El servidor terminó la sesión a propósito: no se reintenta.
    #[error("{0}")]
    Closed(String),
    #[error("SFTP: {0}")]
    Sftp(#[from] russh_sftp::client::error::Error),
    #[error("clave privada: {0}")]
    Key(#[from] russh::keys::Error),
    #[error("SSH: {0}")]
    Ssh(#[from] russh::Error),
}

impl SshError {
    /// Fallo de red: reintentar puede arreglarlo y no arriesga bloquear la cuenta.
    pub fn is_network(&self) -> bool {
        matches!(
            self,
            Self::Timeout(_) | Self::Network(_) | Self::Lost | Self::Ssh(_)
        )
    }
}

/// Destino local de las conexiones que el servidor devuelve (`ssh -R`).
type Incoming = Arc<Mutex<Option<(String, u16)>>>;

/// Con qué se anuncia el servidor, p. ej. `SSH-2.0-ROSSSH`.
type Banner = Arc<Mutex<String>>;

struct Verifier {
    banner: Banner,
    /// Vacío salvo en un túnel remoto: así el servidor no puede abrir canales no pedidos.
    incoming: Incoming,
    host: String,
    /// Clave que el vault tiene registrada para este host.
    known: Option<String>,
    rejected: Arc<Mutex<Option<SshError>>>,
}

impl Verifier {
    fn verify(&self, key: &PublicKey) -> Result<(), SshError> {
        let host = self.host.clone();
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        let presented = key.to_openssh().map_err(russh::keys::Error::from)?;
        match &self.known {
            // Cualquier diferencia, incluido otro algoritmo, cuenta como cambio.
            Some(known)
                if PublicKey::from_openssh(known).is_ok_and(|k| k.key_data() == key.key_data()) =>
            {
                Ok(())
            }
            Some(_) => Err(SshError::KeyChanged { host, fingerprint }),
            None => Err(SshError::UnknownHost {
                host,
                fingerprint,
                key: presented,
            }),
        }
    }
}

impl client::Handler for Verifier {
    type Error = russh::Error;

    async fn kex_done(
        &mut self,
        _shared_secret: Option<&[u8]>,
        _names: &russh::Names,
        session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        if let Ok(mut banner) = self.banner.lock() {
            *banner = String::from_utf8_lossy(session.remote_sshid()).into_owned();
        }
        Ok(())
    }

    async fn check_server_key(
        &mut self,
        presented: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        // Los certificados de host no están soportados todavía: se rechazan.
        let PublicKeyOrCertificate::PublicKey { key, .. } = presented else {
            return Ok(false);
        };
        Ok(match self.verify(key) {
            Ok(()) => true,
            Err(error) => {
                if let Ok(mut slot) = self.rejected.lock() {
                    *slot = Some(error);
                }
                false
            }
        })
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<client::Msg>,
        _connected_address: &str,
        _connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let destination = self.incoming.lock().ok().and_then(|slot| slot.clone());
        // Soltar `reply` sin aceptar rechaza el canal.
        let Some(destination) = destination else {
            return Ok(());
        };
        // Aparte: conectar aquí frenaría toda la sesión.
        tokio::spawn(async move {
            let Ok(mut socket) = tokio::net::TcpStream::connect(destination).await else {
                return;
            };
            reply.accept().await;
            let mut stream = channel.into_stream();
            let _ = tokio::io::copy_bidirectional(&mut socket, &mut stream).await;
        });
        Ok(())
    }
}

/// Clave con la que se registra un host en el vault.
pub fn host_id(target: &Target) -> String {
    format!("{}:{}", target.host, target.port)
}

pub enum Input {
    Data(Vec<u8>),
    Resize {
        cols: u32,
        rows: u32,
    },
    /// Pide otro canal sobre la misma conexión (monitor, SFTP).
    Channel(oneshot::Sender<Result<russh::Channel<client::Msg>, russh::Error>>),
    Banner(oneshot::Sender<String>),
    /// Canal TCP hacia `host:puerto` visto desde el servidor (reenvío de puertos).
    Forward {
        host: String,
        port: u16,
        reply: oneshot::Sender<Result<russh::Channel<client::Msg>, russh::Error>>,
    },
}

/// Ruta como un solo argumento de shell, sin que nada dentro de ella se interprete.
pub(crate) fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Acceso a una sesión viva para tareas laterales, sin abrir otra conexión.
#[derive(Clone)]
pub struct Remote {
    input: mpsc::UnboundedSender<Input>,
    /// Contraseña de sudo: si está, todo corre como administrador.
    sudo: Option<Arc<Zeroizing<String>>>,
}

/// Ubicaciones habituales del servidor SFTP, para lanzarlo con sudo.
const SFTP_SERVER: &str = "for p in /usr/lib/openssh/sftp-server /usr/libexec/openssh/sftp-server \
    /usr/lib/ssh/sftp-server /usr/libexec/sftp-server; do [ -x \"$p\" ] && exec \"$p\"; done; exit 127";

impl Remote {
    pub fn new(input: mpsc::UnboundedSender<Input>) -> Self {
        Remote { input, sudo: None }
    }

    /// La conexión ya terminó.
    pub fn is_closed(&self) -> bool {
        self.input.is_closed()
    }

    pub fn is_elevated(&self) -> bool {
        self.sudo.is_some()
    }

    /// La misma conexión como administrador. Comprueba la contraseña antes de devolverla.
    pub async fn elevate(&self, password: &str) -> Result<Remote, SshError> {
        let root = Remote {
            input: self.input.clone(),
            sudo: Some(Arc::new(Zeroizing::new(password.to_string()))),
        };
        root.run("true").await?;
        Ok(root)
    }

    /// Canal con `command` en marcha, con sudo si corresponde.
    async fn run(&self, command: &str) -> Result<russh::Channel<client::Msg>, SshError> {
        let mut channel = self.channel().await?;
        let Some(password) = &self.sudo else {
            channel.exec(true, command).await?;
            return Ok(channel);
        };
        const ASK: &str = "PUDU-SUDO:";
        const READY: &str = "PUDU-LISTO";
        // `read` retiene la orden hasta que se la suelte: su salida no se pierde aquí.
        let script = format!("echo {READY} >&2; read go; exec sh -c {}", quote(command));
        let line = format!("sudo -S -k -p {ASK} sh -c {}", quote(&script));
        channel.exec(true, line).await?;
        let started = async {
            let mut said = String::new();
            let mut answered = false;
            while let Some(message) = channel.wait().await {
                match message {
                    ChannelMsg::ExtendedData { data, .. } if said.len() < 4096 => {
                        said.push_str(&String::from_utf8_lossy(&data));
                    }
                    ChannelMsg::ExitStatus { .. } | ChannelMsg::Failure => break,
                    _ => continue,
                }
                if said.contains(READY) {
                    channel.data(&b"\n"[..]).await?;
                    return Ok(());
                }
                let asked = said.matches(ASK).count();
                if asked > 1 {
                    return Err(SshError::Command("contraseña de sudo incorrecta".into()));
                }
                if asked == 1 && !answered {
                    answered = true;
                    let input = Zeroizing::new(format!("{}\n", password.as_str()));
                    channel.data(input.as_bytes()).await?;
                }
            }
            Err(SshError::Command(format!(
                "sudo no está disponible: {}",
                said.replace(ASK, "").trim()
            )))
        };
        tokio::time::timeout(Duration::from_secs(30), started)
            .await
            .map_err(|_| SshError::Command("sudo no respondió".into()))??;
        Ok(channel)
    }

    async fn channel(&self) -> Result<russh::Channel<client::Msg>, SshError> {
        let closed = || SshError::Ssh(russh::Error::Disconnect);
        let (send, receive) = oneshot::channel();
        self.input
            .send(Input::Channel(send))
            .map_err(|_| closed())?;
        Ok(receive.await.map_err(|_| closed())??)
    }

    /// Anuncio SSH del servidor; no le envía nada.
    pub async fn banner(&self) -> String {
        let (send, receive) = oneshot::channel();
        if self.input.send(Input::Banner(send)).is_err() {
            return String::new();
        }
        receive.await.unwrap_or_default()
    }

    /// Para equipos que no admiten `exec`: escribe la orden en una shell y devuelve lo que
    /// responda en unos segundos.
    pub(crate) async fn ask_shell(&self, command: &str) -> Result<String, SshError> {
        let mut channel = self.channel().await?;
        channel
            .request_pty(false, "vt100", 200, 1000, 0, 0, &[])
            .await?;
        channel.request_shell(false).await?;
        channel.data(format!("{command}\r").as_bytes()).await?;
        let mut out = Vec::new();
        let read = async {
            while let Some(message) = channel.wait().await {
                if let ChannelMsg::Data { data } = message {
                    out.extend_from_slice(&data);
                    if out.len() > 64 * 1024 {
                        break;
                    }
                }
            }
        };
        // Una shell no avisa cuándo terminó de responder.
        let _ = tokio::time::timeout(Duration::from_secs(6), read).await;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Canal hacia `host:puerto` alcanzable desde el servidor.
    pub async fn forward(
        &self,
        host: String,
        port: u16,
    ) -> Result<russh::ChannelStream<client::Msg>, SshError> {
        let closed = || SshError::Ssh(russh::Error::Disconnect);
        let (reply, receive) = oneshot::channel();
        let request = Input::Forward { host, port, reply };
        self.input.send(request).map_err(|_| closed())?;
        Ok(receive.await.map_err(|_| closed())??.into_stream())
    }

    /// Entrada y salida de un comando en marcha (protocolo SCP).
    pub(crate) async fn exec_stream(
        &self,
        command: &str,
    ) -> Result<russh::ChannelStream<client::Msg>, SshError> {
        Ok(self.run(command).await?.into_stream())
    }

    /// Ejecuta un comando y devuelve stdout; si falla sin salida, el error es su stderr.
    pub async fn exec(&self, command: &str) -> Result<String, SshError> {
        self.exec_input(command, &[]).await
    }

    /// Como `exec`, escribiendo `input` en la entrada estándar: así un secreto no va en la orden.
    pub async fn exec_input(&self, command: &str, input: &[u8]) -> Result<String, SshError> {
        // Tope para que un comando desbocado no agote la memoria.
        const LIMIT: usize = 4 * 1024 * 1024;
        let mut channel = self.run(command).await?;
        if !input.is_empty() {
            channel.data(input).await?;
        }
        channel.eof().await?;
        let (mut out, mut err, mut status) = (Vec::new(), Vec::new(), None);
        while let Some(message) = channel.wait().await {
            match message {
                ChannelMsg::Data { data } if out.len() < LIMIT => out.extend_from_slice(&data),
                ChannelMsg::ExtendedData { data, .. } if err.len() < LIMIT => {
                    err.extend_from_slice(&data)
                }
                ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                ChannelMsg::Failure => {
                    return Err(SshError::Command(
                        "el servidor no permite ejecutar comandos".into(),
                    ));
                }
                _ => {}
            }
        }
        if status.is_some_and(|s| s != 0) && out.is_empty() {
            return Err(SshError::Command(
                String::from_utf8_lossy(&err).trim().to_string(),
            ));
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Requiere un runtime de tokio.
    pub async fn sftp(&self) -> Result<russh_sftp::client::SftpSession, SshError> {
        let channel = match self.sudo {
            Some(_) => self.run(SFTP_SERVER).await?,
            None => {
                let channel = self.channel().await?;
                channel.request_subsystem(true, "sftp").await?;
                channel
            }
        };
        Ok(russh_sftp::client::SftpSession::new(channel.into_stream()).await?)
    }
}

pub struct Session {
    handles: Vec<client::Handle<Verifier>>,
    banner: Banner,
    channel: russh::Channel<client::Msg>,
}

/// Atiende la petición de un canal. Si nadie espera ya la respuesta, el canal se cierra al soltarlo.
async fn serve(handle: &client::Handle<Verifier>, banner: &Banner, request: Input) {
    match request {
        Input::Banner(reply) => {
            let _ = reply.send(banner.lock().map(|b| b.clone()).unwrap_or_default());
        }
        Input::Channel(reply) => {
            let _ = reply.send(handle.channel_open_session().await);
        }
        Input::Forward { host, port, reply } => {
            let opened = handle
                .channel_open_direct_tcpip(host, port.into(), "127.0.0.1", 0)
                .await;
            let _ = reply.send(opened);
        }
        Input::Data(_) | Input::Resize { .. } => {}
    }
}

/// Conexión SSH sin terminal (archivos). Se cierra al soltar el último [`Remote`].
pub async fn open(
    route: &[Target],
    known: impl Fn(&str) -> Option<String>,
) -> Result<Remote, SshError> {
    Ok(serve_hops(Hops::connect(route, known).await?))
}

/// Como [`open`], pidiendo además al servidor que escuche en su loopback:`port` y devuelva
/// cada conexión a `destination`, vista desde este equipo. Devuelve el puerto que quedó.
pub(crate) async fn reverse(
    route: &[Target],
    known: impl Fn(&str) -> Option<String>,
    port: u16,
    destination: (String, u16),
) -> Result<(Remote, u16), SshError> {
    let incoming = Incoming::default();
    let hops = Hops::connect_receiving(route, known, incoming.clone()).await?;
    let Some(last) = hops.0.last() else {
        return Err(SshError::Ssh(russh::Error::Disconnect));
    };
    if let Ok(mut slot) = incoming.lock() {
        *slot = Some(destination);
    }
    let asked = last.tcpip_forward("127.0.0.1", port.into());
    let assigned = tokio::time::timeout(Duration::from_secs(20), asked)
        .await
        .map_err(|_| SshError::Command("el servidor no respondió".into()))?
        .map_err(|e| {
            SshError::Command(format!(
                "el servidor no permite escuchar en el puerto {port}: {e}"
            ))
        })?;
    // El servidor solo informa el puerto cuando se le pidió que lo eligiera.
    let port = if port == 0 { assigned as u16 } else { port };
    Ok((serve_hops(hops), port))
}

fn serve_hops(hops: Hops) -> Remote {
    let (sender, mut requests) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        if let Some(last) = hops.0.last() {
            let mut check = tokio::time::interval(Duration::from_secs(5));
            loop {
                tokio::select! {
                    request = requests.recv() => match request {
                        Some(request) => serve(last, &hops.1, request).await,
                        None => break,
                    },
                    // Al soltar `requests`, quien tenga un `Remote` ve que se cayó.
                    _ = check.tick() => if last.is_closed() {
                        break;
                    },
                }
            }
        }
        for handle in hops.0.iter().rev() {
            // La sesión ya puede estar cerrada por el servidor.
            let _ = handle.disconnect(Disconnect::ByApplication, "", "es").await;
        }
    });
    Remote::new(sender)
}

async fn authenticate(
    handle: &mut client::Handle<Verifier>,
    target: &Target,
) -> Result<(), SshError> {
    let user = target.user.as_str();
    let key = match (&target.secret, &target.key_file) {
        (Some(Secret::Password(password)), _) => {
            let result = handle
                .authenticate_password(user, password.as_str())
                .await?;
            return result
                .success()
                .then_some(())
                .ok_or_else(|| SshError::Auth(user.into()));
        }
        (Some(Secret::PrivateKey { pem, passphrase }), _) => {
            decode_secret_key(pem, passphrase.as_deref())?
        }
        (None, Some(file)) => load_secret_key(expand_home(file), None)?,
        (None, None) => return Err(SshError::NoCredential(host_id(target))),
    };
    // Preguntarlo puede costar un segundo y solo importa con RSA.
    let hash = if key.algorithm().is_rsa() {
        handle.best_supported_rsa_hash().await?.flatten()
    } else {
        None
    };
    let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
    let result = handle.authenticate_publickey(user, key).await?;
    result
        .success()
        .then_some(())
        .ok_or_else(|| SshError::Auth(user.into()))
}

fn expand_home(path: &str) -> std::path::PathBuf {
    match (path.strip_prefix("~/"), directories::BaseDirs::new()) {
        (Some(rest), Some(dirs)) => dirs.home_dir().join(rest),
        _ => path.into(),
    }
}

/// Cadena de conexiones SSH autenticadas; cada una viaja dentro de la anterior.
pub(crate) struct Hops(Vec<client::Handle<Verifier>>, Banner);

/// Todo lo que russh sabe hablar: primero lo de siempre, al final lo débil (SHA-1, CBC, 3DES).
/// Solo se llega a lo débil si el servidor no ofrece nada mejor. `none` nunca se ofrece.
fn algorithms() -> Preferred {
    fn extend<T: Clone + AsRef<str>>(defaults: &[T], all: &[&T]) -> Vec<T> {
        let mut rest: Vec<T> = all
            .iter()
            .map(|&name| name.clone())
            .filter(|name| !["none", "clear"].contains(&name.as_ref()))
            .filter(|name| defaults.iter().all(|d| d.as_ref() != name.as_ref()))
            .collect();
        rest.sort_by_key(|name| {
            let name = name.as_ref();
            (
                name.contains("3des"),
                name.contains("group1-"),
                name.contains("sha1"),
                name.ends_with("cbc"),
            )
        });
        [defaults, &rest].concat()
    }
    let mut preferred = Preferred::DEFAULT;
    preferred.kex = extend(&preferred.kex, kex::ALL_KEX_ALGORITHMS).into();
    preferred.cipher = extend(&preferred.cipher, cipher::ALL_CIPHERS).into();
    preferred.mac = extend(&preferred.mac, mac::ALL_MAC_ALGORITHMS).into();
    preferred.key.to_mut().push(Algorithm::Dsa);
    preferred
}

impl Hops {
    pub(crate) async fn connect(
        route: &[Target],
        known: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, SshError> {
        Self::connect_receiving(route, known, Incoming::default()).await
    }

    /// `incoming` solo se le entrega al último salto.
    async fn connect_receiving(
        route: &[Target],
        known: impl Fn(&str) -> Option<String>,
        incoming: Incoming,
    ) -> Result<Self, SshError> {
        let mut config = client::Config::default();
        // Con 3 sin respuesta se da por caída: cerca de un minuto.
        config.keepalive_interval = Some(Duration::from_secs(15));
        // Sin esto, cada paso de la conexión y cada tecla pueden esperar al siguiente paquete.
        config.nodelay = true;
        config.preferred = algorithms();
        // Equipos antiguos no llegan a los 3072 bits que se piden por defecto.
        config.gex = client::GexParams::new(2048, 8192, 8192)?;
        let config = Arc::new(config);
        let mut handles: Vec<client::Handle<Verifier>> = Vec::new();
        let banner = Banner::default();
        for (index, target) in route.iter().enumerate() {
            let rejected = Arc::new(Mutex::new(None));
            let verifier = Verifier {
                banner: banner.clone(),
                incoming: if index + 1 == route.len() {
                    incoming.clone()
                } else {
                    Incoming::default()
                },
                host: host_id(target),
                known: known(&host_id(target)),
                rejected: rejected.clone(),
            };
            let connecting = async {
                match handles.last() {
                    None => {
                        client::connect(
                            config.clone(),
                            (target.host.as_str(), target.port),
                            verifier,
                        )
                        .await
                    }
                    Some(jump) => {
                        let channel = jump
                            .channel_open_direct_tcpip(
                                target.host.clone(),
                                target.port.into(),
                                "127.0.0.1",
                                0,
                            )
                            .await?;
                        client::connect_stream(config.clone(), channel.into_stream(), verifier)
                            .await
                    }
                }
            };
            let result = tokio::time::timeout(Duration::from_secs(20), connecting)
                .await
                .map_err(|_| SshError::Timeout(host_id(target)))?;
            let mut handle = result.map_err(|e| {
                let reason = rejected.lock().ok().and_then(|mut slot| slot.take());
                reason.unwrap_or(SshError::Ssh(e))
            })?;
            tokio::time::timeout(Duration::from_secs(30), authenticate(&mut handle, target))
                .await
                .map_err(|_| SshError::Timeout(host_id(target)))??;
            handles.push(handle);
        }
        Ok(Hops(handles, banner))
    }

    /// Canal TCP desde el último salto hasta `host:puerto`.
    pub(crate) async fn tunnel(
        &self,
        host: &str,
        port: u16,
    ) -> Result<russh::ChannelStream<client::Msg>, SshError> {
        let Some(last) = self.0.last() else {
            return Err(SshError::Ssh(russh::Error::Disconnect));
        };
        let channel = last
            .channel_open_direct_tcpip(host.to_string(), port.into(), "127.0.0.1", 0)
            .await?;
        Ok(channel.into_stream())
    }
}

impl Session {
    /// `route` viene de [`crate::model::Data::route`]; `known` busca la clave registrada de un host.
    pub async fn connect(
        route: &[Target],
        known: impl Fn(&str) -> Option<String>,
        cols: u32,
        rows: u32,
    ) -> Result<Self, SshError> {
        Self::connect_in(route, known, cols, rows, None).await
    }

    /// Con `tmux`, la shell queda en la sesión de ese nombre y sobrevive a la desconexión.
    /// Si el host no tiene `tmux`, es una shell normal. Solo letras, números y guiones.
    pub async fn connect_in(
        route: &[Target],
        known: impl Fn(&str) -> Option<String>,
        cols: u32,
        rows: u32,
        tmux: Option<&str>,
    ) -> Result<Self, SshError> {
        let handles = Hops::connect(route, known).await?;
        let Some(last) = handles.0.last() else {
            return Err(SshError::Ssh(russh::Error::Disconnect));
        };
        let channel = last.channel_open_session().await?;
        channel
            .request_pty(false, "xterm-256color", cols, rows, 0, 0, &[])
            .await?;
        match tmux {
            Some(name) => {
                let script = format!(
                    "command -v tmux >/dev/null 2>&1 && exec tmux new-session -A -s {}; \
                     exec \"${{SHELL:-/bin/sh}}\" -l",
                    quote(name)
                );
                channel
                    .exec(false, format!("exec sh -c {}", quote(&script)))
                    .await?;
            }
            None => channel.request_shell(false).await?,
        }
        Ok(Session {
            handles: handles.0,
            banner: handles.1,
            channel,
        })
    }

    /// Bombea datos hasta que se cierre la sesión o se suelte el emisor de `input`.
    pub async fn run(
        self,
        mut input: mpsc::UnboundedReceiver<Input>,
        mut output: impl FnMut(&[u8]),
    ) -> Result<(), SshError> {
        let (mut reader, writer) = self.channel.split();
        // Aparte del teclado: abrir un canal no debe frenar lo que se escribe.
        let (open, mut requests) = mpsc::unbounded_channel::<Input>();
        let last = self.handles.last();
        let banner = self.banner;
        let pump_channels = async {
            if let Some(handle) = last {
                while let Some(request) = requests.recv().await {
                    serve(handle, &banner, request).await;
                }
            }
            std::future::pending::<()>().await
        };
        let pump_input = async {
            while let Some(message) = input.recv().await {
                match message {
                    Input::Data(bytes) => writer.data_bytes(bytes).await?,
                    Input::Resize { cols, rows } => writer.window_change(cols, rows, 0, 0).await?,
                    // El receptor vive en este mismo futuro.
                    request @ (Input::Channel(_) | Input::Banner(_) | Input::Forward { .. }) => {
                        drop(open.send(request))
                    }
                }
            }
            Ok::<_, russh::Error>(())
        };
        let pump_output = async {
            while let Some(message) = reader.wait().await {
                match message {
                    ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => {
                        output(&data)
                    }
                    ChannelMsg::Close => return true,
                    _ => {}
                }
            }
            false
        };
        let result = tokio::select! {
            sent = pump_input => sent.map_err(SshError::from),
            // Sin cierre del canal, fue la conexión la que se cayó.
            closed = pump_output => if closed { Ok(()) } else { Err(SshError::Lost) },
            () = pump_channels => Ok(()),
        };
        for handle in self.handles.iter().rev() {
            // La sesión ya puede estar cerrada por el servidor.
            let _ = handle.disconnect(Disconnect::ByApplication, "", "es").await;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn offers_legacy_algorithms_last_and_never_none() {
        let p = super::algorithms();
        let kex: Vec<&str> = p.kex.iter().map(AsRef::as_ref).collect();
        let cipher: Vec<&str> = p.cipher.iter().map(AsRef::as_ref).collect();
        assert_eq!(kex[0], "mlkem768x25519-sha256");
        assert!(kex.contains(&"diffie-hellman-group1-sha1"));
        assert_eq!(cipher.last(), Some(&"3des-cbc"));
        assert!(!kex.contains(&"none") && !cipher.contains(&"none") && !cipher.contains(&"clear"));
        assert!(p.mac.iter().all(|m| m.as_ref() != "none"));
    }
}
