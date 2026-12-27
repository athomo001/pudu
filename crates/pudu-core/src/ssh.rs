//! Sesión SSH interactiva con saltos encadenados y verificación de host key en cada salto.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::keys::ssh_key::{HashAlg, PublicKey};
use russh::keys::{
    PrivateKeyWithHashAlg, PublicKeyOrCertificate, decode_secret_key, load_secret_key,
};
use russh::{ChannelMsg, Disconnect, client};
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
    #[error("SFTP: {0}")]
    Sftp(#[from] russh_sftp::client::error::Error),
    #[error("clave privada: {0}")]
    Key(#[from] russh::keys::Error),
    #[error("SSH: {0}")]
    Ssh(#[from] russh::Error),
}

struct Verifier {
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
    channel: russh::Channel<client::Msg>,
}

/// Atiende la petición de un canal. Si nadie espera ya la respuesta, el canal se cierra al soltarlo.
async fn serve(handle: &client::Handle<Verifier>, request: Input) {
    match request {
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
    let hops = Hops::connect(route, known).await?;
    let (sender, mut requests) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        if let Some(last) = hops.0.last() {
            while let Some(request) = requests.recv().await {
                serve(last, request).await;
            }
        }
        for handle in hops.0.iter().rev() {
            // La sesión ya puede estar cerrada por el servidor.
            let _ = handle.disconnect(Disconnect::ByApplication, "", "es").await;
        }
    });
    Ok(Remote::new(sender))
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
    let hash = handle.best_supported_rsa_hash().await?.flatten();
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
pub(crate) struct Hops(Vec<client::Handle<Verifier>>);

impl Hops {
    pub(crate) async fn connect(
        route: &[Target],
        known: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, SshError> {
        let mut config = client::Config::default();
        config.keepalive_interval = Some(Duration::from_secs(30));
        let config = Arc::new(config);
        let mut handles: Vec<client::Handle<Verifier>> = Vec::new();
        for target in route {
            let rejected = Arc::new(Mutex::new(None));
            let verifier = Verifier {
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
        Ok(Hops(handles))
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
        let handles = Hops::connect(route, known).await?;
        let Some(last) = handles.0.last() else {
            return Err(SshError::Ssh(russh::Error::Disconnect));
        };
        let channel = last.channel_open_session().await?;
        channel
            .request_pty(false, "xterm-256color", cols, rows, 0, 0, &[])
            .await?;
        channel.request_shell(false).await?;
        Ok(Session {
            handles: handles.0,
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
        let pump_channels = async {
            if let Some(handle) = last {
                while let Some(request) = requests.recv().await {
                    serve(handle, request).await;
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
                    request @ (Input::Channel(_) | Input::Forward { .. }) => {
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
                    ChannelMsg::Close => break,
                    _ => {}
                }
            }
        };
        let result = tokio::select! {
            sent = pump_input => sent,
            () = pump_output => Ok(()),
            () = pump_channels => Ok(()),
        };
        for handle in self.handles.iter().rev() {
            // La sesión ya puede estar cerrada por el servidor.
            let _ = handle.disconnect(Disconnect::ByApplication, "", "es").await;
        }
        Ok(result?)
    }
}
