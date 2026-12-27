//! Transporte hacia un destino: directo o dentro de una cadena de saltos SSH.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};

use crate::model::Target;
use crate::ssh::{Hops, Remote, SshError, host_id};

pub trait Io: AsyncRead + AsyncWrite + Unpin + Send + Sync {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + Sync> Io for T {}

/// El túnel se cierra al soltar esto.
pub struct Link {
    pub stream: Box<dyn Io>,
    pub(crate) _hops: Option<Hops>,
}

/// `route` son los saltos y, al final, el destino.
pub async fn open(route: &[Target], known: &BTreeMap<String, String>) -> Result<Link, SshError> {
    let Some((target, jumps)) = route.split_last() else {
        return Err(SshError::Command("falta el destino".into()));
    };
    let timeout = || SshError::Timeout(host_id(target));
    let connecting = async {
        if jumps.is_empty() {
            let stream = TcpStream::connect((target.host.as_str(), target.port))
                .await
                .map_err(|e| SshError::Command(format!("{}: {e}", host_id(target))))?;
            // Sin esto, cada pulsación de tecla puede esperar al paquete siguiente.
            let _ = stream.set_nodelay(true);
            return Ok(Link {
                stream: Box::new(stream),
                _hops: None,
            });
        }
        let hops = Hops::connect(jumps, |host: &str| known.get(host).cloned()).await?;
        let stream = Box::new(hops.tunnel(&target.host, target.port).await?);
        Ok(Link {
            stream,
            _hops: Some(hops),
        })
    };
    tokio::time::timeout(Duration::from_secs(60), connecting)
        .await
        .map_err(|_| timeout())?
}

/// Escucha solo en loopback; se detiene al soltarlo.
pub struct Listener {
    pub port: u16,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Ofrece un canal ya abierto en un puerto de loopback, para una sola conexión.
pub(crate) async fn relay(mut link: Link) -> Result<Listener, SshError> {
    let fail = |e: std::io::Error| SshError::Command(format!("Puerto local: {e}"));
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(fail)?;
    let port = listener.local_addr().map_err(fail)?.port();
    let task = tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            let _ = tokio::io::copy_bidirectional(&mut socket, &mut link.stream).await;
        }
    });
    Ok(Listener { port, task })
}

/// Reenvío local: `127.0.0.1:local` llega a `host:port` a través de la sesión SSH.
/// `local` = 0 elige un puerto libre.
pub async fn forward(
    remote: Remote,
    local: u16,
    host: String,
    port: u16,
) -> Result<Listener, SshError> {
    let fail = |e: std::io::Error| SshError::Command(format!("Puerto local {local}: {e}"));
    let listener = TcpListener::bind(("127.0.0.1", local))
        .await
        .map_err(fail)?;
    let local = listener.local_addr().map_err(fail)?.port();
    let host = Arc::new(host);
    let task = tokio::spawn(async move {
        // Las conexiones viven dentro de esta tarea y caen con ella.
        let mut connections = tokio::task::JoinSet::new();
        while let Ok((mut socket, _)) = listener.accept().await {
            while connections.try_join_next().is_some() {}
            let (remote, host) = (remote.clone(), host.clone());
            connections.spawn(async move {
                // Si el destino no responde, el cliente ve la conexión cerrada.
                if let Ok(mut stream) = remote.forward(host.to_string(), port).await {
                    let _ = tokio::io::copy_bidirectional(&mut socket, &mut stream).await;
                }
            });
        }
    });
    Ok(Listener { port: local, task })
}
