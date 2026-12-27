//! Transporte hacia un destino: directo o dentro de una cadena de saltos SSH.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::model::{Target, TunnelKind, parse_destination};
use crate::ssh::{self, Hops, Remote, SshError, host_id};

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
    listen(remote, local, Some((host, port))).await
}

/// Sin `fixed`, cada cliente dice su destino por SOCKS5.
async fn listen(
    remote: Remote,
    local: u16,
    fixed: Option<(String, u16)>,
) -> Result<Listener, SshError> {
    let fail = |e: std::io::Error| SshError::Command(format!("Puerto local {local}: {e}"));
    let listener = TcpListener::bind(("127.0.0.1", local))
        .await
        .map_err(fail)?;
    let local = listener.local_addr().map_err(fail)?.port();
    let fixed = Arc::new(fixed);
    let task = tokio::spawn(async move {
        // Las conexiones viven dentro de esta tarea y caen con ella.
        let mut connections = tokio::task::JoinSet::new();
        while let Ok((mut socket, _)) = listener.accept().await {
            while connections.try_join_next().is_some() {}
            let (remote, fixed) = (remote.clone(), fixed.clone());
            connections.spawn(async move {
                let socks = fixed.is_none();
                let destination = match fixed.as_ref() {
                    Some(destination) => destination.clone(),
                    None => match socks_request(&mut socket).await {
                        Ok(destination) => destination,
                        Err(_) => return,
                    },
                };
                // Si el destino no responde, el cliente ve la conexión cerrada.
                let opened = remote.forward(destination.0, destination.1).await;
                if socks && socks_reply(&mut socket, opened.is_ok()).await.is_err() {
                    return;
                }
                if let Ok(mut stream) = opened {
                    let _ = tokio::io::copy_bidirectional(&mut socket, &mut stream).await;
                }
            });
        }
    });
    Ok(Listener { port: local, task })
}

/// Saludo y petición SOCKS5: solo CONNECT y sin contraseña (se escucha en loopback).
async fn socks_request(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
) -> std::io::Result<(String, u16)> {
    let bad = || std::io::Error::from(std::io::ErrorKind::InvalidData);
    let mut head = [0; 2];
    stream.read_exact(&mut head).await?;
    let mut methods = vec![0; head[1].into()];
    stream.read_exact(&mut methods).await?;
    if head[0] != 5 || !methods.contains(&0) {
        stream.write_all(&[5, 0xff]).await?;
        return Err(bad());
    }
    stream.write_all(&[5, 0]).await?;
    let mut request = [0; 4];
    stream.read_exact(&mut request).await?;
    if request[..2] != [5, 1] {
        return Err(bad());
    }
    let host = match request[3] {
        1 => {
            let mut ip = [0; 4];
            stream.read_exact(&mut ip).await?;
            std::net::Ipv4Addr::from(ip).to_string()
        }
        3 => {
            let mut name = vec![0; stream.read_u8().await?.into()];
            stream.read_exact(&mut name).await?;
            String::from_utf8(name).map_err(|_| bad())?
        }
        4 => {
            let mut ip = [0; 16];
            stream.read_exact(&mut ip).await?;
            std::net::Ipv6Addr::from(ip).to_string()
        }
        _ => return Err(bad()),
    };
    Ok((host, stream.read_u16().await?))
}

async fn socks_reply(
    stream: &mut (impl AsyncWrite + Unpin),
    connected: bool,
) -> std::io::Result<()> {
    let code = if connected { 0 } else { 5 };
    stream.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0]).await
}

/// Regla de túnel encendida, con su propia conexión SSH. Soltarla la apaga.
pub struct Running {
    /// Puerto que quedó escuchando: en este equipo, o en el servidor si es remoto.
    pub port: u16,
    _listener: Option<Listener>,
    remote: Remote,
}

impl Running {
    pub fn is_alive(&self) -> bool {
        !self.remote.is_closed()
    }
}

/// `route` llega hasta el host de la regla.
pub async fn start(
    route: &[Target],
    known: &BTreeMap<String, String>,
    kind: TunnelKind,
    port: u16,
    destination: &str,
) -> Result<Running, SshError> {
    let destination = match kind {
        TunnelKind::Dynamic => None,
        _ => Some(
            parse_destination(destination)
                .ok_or_else(|| SshError::Command("El destino debe ser host:puerto".into()))?,
        ),
    };
    let known = |host: &str| known.get(host).cloned();
    if let (TunnelKind::Remote, Some(destination)) = (kind, &destination) {
        let (remote, port) = ssh::reverse(route, known, port, destination.clone()).await?;
        return Ok(Running {
            port,
            _listener: None,
            remote,
        });
    }
    let remote = ssh::open(route, known).await?;
    let listener = listen(remote.clone(), port, destination).await?;
    Ok(Running {
        port: listener.port,
        _listener: Some(listener),
        remote,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn socks5_connect_and_rejections() {
        let ask = |bytes: Vec<u8>| async move {
            let (mut client, mut server) = tokio::io::duplex(512);
            client.write_all(&bytes).await.unwrap();
            client.shutdown().await.unwrap();
            socks_request(&mut server).await.ok()
        };
        let named = [&[5, 1, 0, 5, 1, 0, 3, 2][..], b"db", &[0x15, 0x38]].concat();
        assert_eq!(ask(named).await, Some(("db".into(), 5432)));
        let ip = vec![5, 1, 0, 5, 1, 0, 1, 10, 0, 0, 1, 0, 80];
        assert_eq!(ask(ip).await, Some(("10.0.0.1".into(), 80)));
        // Versión 4, sin método anónimo, BIND y petición cortada.
        for bad in [
            vec![4, 1],
            vec![5, 1, 2],
            vec![5, 1, 0, 5, 2, 0, 1],
            vec![5],
        ] {
            assert_eq!(ask(bad.clone()).await, None, "{bad:?}");
        }
    }
}
