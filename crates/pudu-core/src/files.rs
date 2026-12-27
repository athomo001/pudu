//! Un mismo explorador para este equipo, SFTP, SCP, FTP(S) y WebDAV.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures_util::StreamExt;
use percent_encoding::percent_decode_str;
use suppaftp::tokio::{AsyncRustlsConnector, AsyncRustlsFtpStream, TokioTlsStream};
use suppaftp::types::FileType;
use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_util::io::{InspectReader, InspectWriter};

use crate::ssh::{Remote, SshError, quote};
use crate::tls;

/// Servidor FTP o WebDAV.
pub struct Server {
    /// Host para FTP (`ftp://host` = sin cifrar) o URL completa para WebDAV.
    pub address: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    /// Huella de certificado que el usuario ya aceptó.
    pub pinned: Option<String>,
}

#[derive(Clone)]
pub enum Store {
    /// Este equipo.
    Local,
    Sftp(Remote),
    /// Servidores sin SFTP (Dropbear, routers): copia con `scp`, el resto por shell.
    Scp(Remote),
    Ftp(Arc<Server>),
    WebDav(Arc<Server>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub directory: bool,
    pub size: u64,
}

fn fail(error: impl std::fmt::Display) -> SshError {
    SshError::Command(error.to_string())
}

/// Resuelve `.` y `..` sin salirse de la raíz.
fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

fn sorted(mut entries: Vec<Entry>) -> Vec<Entry> {
    entries.sort_by(|a, b| (!a.directory, &a.name).cmp(&(!b.directory, &b.name)));
    entries
}

/// `name` dentro de `folder`.
pub fn child(folder: &str, name: &str) -> String {
    format!("{}/{name}", folder.trim_end_matches('/'))
}

/// El nombre lo decide el otro extremo: no puede salirse de la carpeta de destino.
pub fn safe_name(name: &str) -> bool {
    !name.contains(['/', '\\', ':', '\0', '\n', '\r']) && !matches!(name, "" | "." | "..")
}

/// Sin TLS la contraseña viaja en claro: solo si el usuario escribió `ftp://`.
pub fn is_plain_ftp(address: &str) -> bool {
    address.starts_with("ftp://")
}

// shortcut: una conexión por operación; reutilizarla si la latencia molesta.
async fn ftp(server: &Server) -> Result<Ftp, SshError> {
    let host = server
        .address
        .strip_prefix("ftp://")
        .unwrap_or(&server.address);
    let (user, password) = if server.user.is_empty() {
        ("anonymous", "anonymous@")
    } else {
        (server.user.as_str(), server.password.as_str())
    };
    if is_plain_ftp(&server.address) {
        let mut stream = suppaftp::tokio::AsyncFtpStream::connect((host, server.port))
            .await
            .map_err(fail)?;
        stream.set_passive_nat_workaround(true);
        stream.login(user, password).await.map_err(fail)?;
        return Ok(Ftp::Plain(stream));
    }
    let rejected = tls::Rejected::default();
    let config = tls::config(
        &format!("{host}:{}", server.port),
        server.pinned.clone(),
        rejected.clone(),
    )?;
    let connector = AsyncRustlsConnector::from(tokio_rustls::TlsConnector::from(Arc::new(config)));
    let mut stream = AsyncRustlsFtpStream::connect((host, server.port))
        .await
        .map_err(fail)?
        .into_secure(connector, host)
        .await
        .map_err(|e| tls::reason(&rejected, e))?;
    stream.set_passive_nat_workaround(true);
    stream.login(user, password).await.map_err(fail)?;
    Ok(Ftp::Secure(stream))
}

enum Ftp {
    Plain(suppaftp::tokio::AsyncFtpStream),
    Secure(AsyncRustlsFtpStream),
}

/// El mismo código sirve para la conexión cifrada y la que no.
macro_rules! with_ftp {
    ($server:expr, $work:ident($($arg:expr),*)) => {
        match ftp($server).await? {
            Ftp::Plain(stream) => $work(stream, $($arg),*).await,
            Ftp::Secure(stream) => $work(stream, $($arg),*).await,
        }
    };
}

async fn ftp_mkdir<T: TokioTlsStream + Send>(
    mut stream: Client<T>,
    path: &str,
) -> Result<(), SshError> {
    stream.mkdir(path).await.map_err(fail)
}

async fn ftp_rename<T: TokioTlsStream + Send>(
    mut stream: Client<T>,
    from: &str,
    to: &str,
) -> Result<(), SshError> {
    stream.rename(from, to).await.map_err(fail)
}

async fn ftp_remove<T: TokioTlsStream + Send>(
    mut stream: Client<T>,
    path: &str,
    directory: bool,
) -> Result<(), SshError> {
    match directory {
        true => stream.rmdir(path).await.map_err(fail),
        false => stream.rm(path).await.map_err(fail),
    }
}

type Client<T> = suppaftp::tokio::ImplAsyncFtpStream<T>;

async fn ftp_list<T: TokioTlsStream + Send>(
    mut stream: Client<T>,
    path: &str,
) -> Result<(String, Vec<Entry>), SshError> {
    if path != "." {
        stream.cwd(path).await.map_err(fail)?;
    }
    let current = stream.pwd().await.map_err(fail)?;
    // MLSD es exacto; los servidores antiguos solo tienen LIST.
    let (lines, exact) = match stream.mlsd(None).await {
        Ok(lines) => (lines, true),
        Err(_) => (stream.list(None).await.map_err(fail)?, false),
    };
    let entries = lines
        .iter()
        .filter_map(|line| {
            let file = if exact {
                suppaftp::list::ListParser::parse_mlsd(line).ok()?
            } else {
                suppaftp::list::File::try_from(line.as_str()).ok()?
            };
            (!matches!(file.name(), "." | "..")).then(|| Entry {
                name: file.name().to_string(),
                directory: file.is_directory(),
                size: file.size() as u64,
            })
        })
        .collect();
    let _ = stream.quit().await;
    Ok((current, sorted(entries)))
}

async fn ftp_download<T: TokioTlsStream + Send>(
    mut stream: Client<T>,
    path: &str,
    to: &mut (impl AsyncWrite + Unpin + Send),
) -> Result<(), SshError> {
    stream.transfer_type(FileType::Binary).await.map_err(fail)?;
    let mut from = stream.retr_as_stream(path).await.map_err(fail)?;
    tokio::io::copy(&mut from, to).await.map_err(fail)?;
    from.finish().await.map_err(fail)?;
    let _ = stream.quit().await;
    Ok(())
}

async fn ftp_upload<T: TokioTlsStream + Send>(
    mut stream: Client<T>,
    path: &str,
    from: &mut (impl AsyncRead + Unpin + Send),
) -> Result<(), SshError> {
    stream.transfer_type(FileType::Binary).await.map_err(fail)?;
    stream.put_file(path, from).await.map_err(fail)?;
    let _ = stream.quit().await;
    Ok(())
}

/// Cliente HTTP y URL de `path` dentro del recurso WebDAV.
struct Dav {
    client: reqwest::Client,
    url: reqwest::Url,
    rejected: tls::Rejected,
}

impl Dav {
    fn new(server: &Server, path: &str) -> Result<Self, SshError> {
        let mut url = reqwest::Url::parse(&server.address).map_err(fail)?;
        let endpoint = format!(
            "{}:{}",
            url.host_str().unwrap_or_default(),
            url.port_or_known_default().unwrap_or(443)
        );
        url.path_segments_mut()
            .map_err(|()| fail("URL no válida"))?
            .pop_if_empty()
            .extend(path.split('/').filter(|p| !p.is_empty() && *p != "."));
        let rejected = tls::Rejected::default();
        let config = tls::config(&endpoint, server.pinned.clone(), rejected.clone())?;
        let client = reqwest::Client::builder()
            .use_preconfigured_tls(config)
            .connect_timeout(std::time::Duration::from_secs(20))
            .build()
            .map_err(fail)?;
        Ok(Dav {
            client,
            url,
            rejected,
        })
    }

    async fn send(
        &self,
        server: &Server,
        method: &str,
        body: Option<reqwest::Body>,
        headers: &[(&str, &str)],
    ) -> Result<reqwest::Response, SshError> {
        let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(fail)?;
        let mut request = self.client.request(method, self.url.clone());
        if !server.user.is_empty() {
            request = request.basic_auth(&server.user, Some(&server.password));
        }
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        if let Some(body) = body {
            request = request.body(body);
        }
        let response = request
            .send()
            .await
            .map_err(|e| tls::reason(&self.rejected, e))?;
        response.error_for_status().map_err(fail)
    }
}

/// Entradas de una respuesta PROPFIND, sin la propia carpeta.
fn parse_propfind(xml: &str, folder: &str) -> Result<Vec<Entry>, SshError> {
    let document = roxmltree::Document::parse(xml).map_err(fail)?;
    let dav = |node: &roxmltree::Node, name: &str| node.has_tag_name(("DAV:", name));
    let decode = |text: &str| percent_decode_str(text).decode_utf8_lossy().into_owned();
    let folder = decode(folder);
    let mut entries = Vec::new();
    for response in document.descendants().filter(|n| dav(n, "response")) {
        let find = |name: &str| response.descendants().find(|n| dav(n, name));
        let Some(href) = find("href").and_then(|n| n.text()) else {
            continue;
        };
        // El href puede venir como URL completa o solo como ruta.
        let href = match reqwest::Url::parse(href.trim()) {
            Ok(url) => url.path().to_string(),
            Err(_) => href.trim().to_string(),
        };
        let path = decode(&href);
        let path = path.trim_end_matches('/');
        if path == folder.trim_end_matches('/') {
            continue;
        }
        let Some(name) = path.rsplit('/').next().filter(|n| !n.is_empty()) else {
            continue;
        };
        entries.push(Entry {
            name: name.to_string(),
            directory: find("collection").is_some(),
            size: find("getcontentlength")
                .and_then(|n| n.text()?.trim().parse().ok())
                .unwrap_or(0),
        });
    }
    Ok(sorted(entries))
}

async fn local_list(path: &str) -> Result<(String, Vec<Entry>), SshError> {
    let path = match path {
        "." => directories::UserDirs::new()
            .ok_or_else(|| fail("No se encontró la carpeta del usuario"))?
            .home_dir()
            .to_path_buf(),
        // `..` se resuelve por texto, como en los demás destinos.
        path => Path::new(path)
            .components()
            .fold(std::path::PathBuf::new(), |mut out, part| {
                match part {
                    std::path::Component::ParentDir => {
                        out.pop();
                    }
                    part => out.push(part),
                }
                out
            }),
    };
    let mut read = tokio::fs::read_dir(&path).await.map_err(fail)?;
    let mut entries = Vec::new();
    while let Some(item) = read.next_entry().await.map_err(fail)? {
        // Sin seguir enlaces: borrar una carpeta nunca debe vaciar el destino de uno.
        let Ok(data) = item.metadata().await else {
            continue;
        };
        entries.push(Entry {
            name: item.file_name().to_string_lossy().into_owned(),
            directory: data.is_dir(),
            size: if data.is_dir() { 0 } else { data.len() },
        });
    }
    let path = path.to_string_lossy().replace('\\', "/");
    Ok((path, sorted(entries)))
}

/// SCP no sabe listar: se pregunta al shell. Un enlace cuenta como archivo, nunca como carpeta.
async fn shell_list(remote: &Remote, path: &str) -> Result<(String, Vec<Entry>), SshError> {
    let command = format!(
        "cd -- {} && pwd && for f in * .[!.]* ..?*; do \
         [ -e \"$f\" ] || [ -L \"$f\" ] || continue; \
         if [ -d \"$f\" ] && [ ! -L \"$f\" ]; then printf 'd 0 %s\\0' \"$f\"; \
         else printf 'f %s %s\\0' \"$(stat -c %s -- \"$f\" 2>/dev/null || echo 0)\" \"$f\"; fi; done",
        quote(path)
    );
    let text = remote.exec(&command).await?;
    let (current, rest) = text
        .split_once('\n')
        .ok_or_else(|| fail("El servidor no devolvió el listado"))?;
    let entries = rest
        .split_terminator('\0')
        .filter_map(|record| {
            let mut fields = record.splitn(3, ' ');
            Some(Entry {
                directory: fields.next()? == "d",
                size: fields.next()?.parse().unwrap_or(0),
                name: fields.next()?.to_string(),
            })
        })
        .collect();
    Ok((current.to_string(), sorted(entries)))
}

/// Respuesta de `scp`: 0 es correcto; 1 y 2 traen el motivo en una línea.
async fn scp_ack(stream: &mut (impl AsyncRead + Unpin)) -> Result<(), SshError> {
    match stream.read_u8().await.map_err(fail)? {
        0 => Ok(()),
        _ => Err(fail(format!("scp: {}", scp_line(stream).await?))),
    }
}

async fn scp_line(stream: &mut (impl AsyncRead + Unpin)) -> Result<String, SshError> {
    let mut line = Vec::new();
    loop {
        match stream.read_u8().await.map_err(fail)? {
            b'\n' => return Ok(String::from_utf8_lossy(&line).into_owned()),
            byte if line.len() < 4096 => line.push(byte),
            _ => return Err(fail("scp: respuesta demasiado larga")),
        }
    }
}

async fn scp_download(
    remote: &Remote,
    path: &str,
    to: &mut (impl AsyncWrite + Unpin),
) -> Result<(), SshError> {
    let command = format!("scp -f -- {}", quote(path));
    let mut stream = remote.exec_stream(&command).await?;
    stream.write_all(&[0]).await.map_err(fail)?;
    let kind = stream.read_u8().await.map_err(fail)?;
    let header = scp_line(&mut stream).await?;
    if kind != b'C' {
        return Err(fail(format!("scp: {header}")));
    }
    let size: u64 = header
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| fail("scp: cabecera no válida"))?;
    stream.write_all(&[0]).await.map_err(fail)?;
    let copied = tokio::io::copy(&mut (&mut stream).take(size), to)
        .await
        .map_err(fail)?;
    if copied != size {
        return Err(fail("scp: la transferencia se cortó"));
    }
    scp_ack(&mut stream).await?;
    stream.write_all(&[0]).await.map_err(fail)
}

async fn scp_upload(
    remote: &Remote,
    path: &str,
    from: &mut (impl AsyncRead + Unpin),
    length: u64,
) -> Result<(), SshError> {
    let name = path.rsplit('/').next().unwrap_or(path);
    // La cabecera es una línea: un salto en el nombre la rompería.
    if !safe_name(name) {
        return Err(fail(format!("Nombre de archivo no admitido: {name}")));
    }
    let command = format!("scp -t -- {}", quote(path));
    let mut stream = remote.exec_stream(&command).await?;
    scp_ack(&mut stream).await?;
    let header = format!("C0644 {length} {name}\n");
    stream.write_all(header.as_bytes()).await.map_err(fail)?;
    scp_ack(&mut stream).await?;
    let sent = tokio::io::copy(&mut from.take(length), &mut stream)
        .await
        .map_err(fail)?;
    if sent != length {
        return Err(fail("El archivo cambió mientras se subía"));
    }
    stream.write_all(&[0]).await.map_err(fail)?;
    scp_ack(&mut stream).await
}

impl Store {
    /// Devuelve la ruta canónica y su contenido.
    pub async fn list(&self, path: &str) -> Result<(String, Vec<Entry>), SshError> {
        match self {
            Store::Local => local_list(path).await,
            Store::Scp(remote) => shell_list(remote, path).await,
            Store::Sftp(remote) => {
                let sftp = remote.sftp().await?;
                let path = sftp.canonicalize(path).await?.to_string();
                let entries = sftp
                    .read_dir(path.clone())
                    .await?
                    .map(|item| Entry {
                        name: item.file_name().to_string(),
                        directory: item.file_type().is_dir(),
                        size: item.metadata().len(),
                    })
                    .collect();
                Ok((path, sorted(entries)))
            }
            Store::Ftp(server) => {
                let path = match path {
                    "." => ".".to_string(),
                    path => normalize(path),
                };
                with_ftp!(server, ftp_list(&path))
            }
            Store::WebDav(server) => {
                let path = normalize(path);
                let dav = Dav::new(server, &path)?;
                const BODY: &str = "<?xml version=\"1.0\"?><propfind xmlns=\"DAV:\"><prop>\
                                    <resourcetype/><getcontentlength/></prop></propfind>";
                let response = dav
                    .send(
                        server,
                        "PROPFIND",
                        Some(BODY.into()),
                        &[("Depth", "1"), ("Content-Type", "application/xml")],
                    )
                    .await?;
                let folder = response.url().path().to_string();
                let text = response.text().await.map_err(fail)?;
                Ok((path, parse_propfind(&text, &folder)?))
            }
        }
    }

    pub async fn download(
        &self,
        path: &str,
        to: &mut (impl AsyncWrite + Unpin + Send),
    ) -> Result<(), SshError> {
        match self {
            Store::Local => {
                let mut from = File::open(path).await.map_err(fail)?;
                tokio::io::copy(&mut from, to).await.map_err(fail)?;
            }
            Store::Scp(remote) => scp_download(remote, path, to).await?,
            Store::Sftp(remote) => {
                let mut from = remote.sftp().await?.open(path).await?;
                tokio::io::copy(&mut from, to).await.map_err(fail)?;
            }
            Store::Ftp(server) => with_ftp!(server, ftp_download(&normalize(path), to))?,
            Store::WebDav(server) => {
                let response = Dav::new(server, &normalize(path))?
                    .send(server, "GET", None, &[])
                    .await?;
                let mut body = response.bytes_stream();
                while let Some(chunk) = body.next().await {
                    to.write_all(&chunk.map_err(fail)?).await.map_err(fail)?;
                }
            }
        }
        to.flush().await.map_err(fail)
    }

    /// No sobrescribe: el llamador comprueba antes que el nombre no exista.
    pub async fn upload(
        &self,
        path: &str,
        mut from: impl AsyncRead + Unpin + Send + Sync + 'static,
        length: u64,
    ) -> Result<(), SshError> {
        match self {
            Store::Local => {
                let mut to = File::create_new(path).await.map_err(fail)?;
                tokio::io::copy(&mut from, &mut to).await.map_err(fail)?;
                to.flush().await.map_err(fail)?;
            }
            Store::Scp(remote) => scp_upload(remote, path, &mut from, length).await?,
            Store::Sftp(remote) => {
                let mut to = remote.sftp().await?.create(path).await?;
                tokio::io::copy(&mut from, &mut to).await.map_err(fail)?;
                to.shutdown().await.map_err(fail)?;
            }
            Store::Ftp(server) => with_ftp!(server, ftp_upload(&normalize(path), &mut from))?,
            Store::WebDav(server) => {
                let length = length.to_string();
                let stream = tokio_util::io::ReaderStream::new(from);
                Dav::new(server, &normalize(path))?
                    .send(
                        server,
                        "PUT",
                        Some(reqwest::Body::wrap_stream(stream)),
                        // Otra protección contra pisar un archivo creado entretanto.
                        &[("Content-Length", &length), ("If-None-Match", "*")],
                    )
                    .await?;
            }
        }
        self.adopt(path).await
    }

    /// Lo creado como administrador queda con el dueño y el grupo de su carpeta, no de root.
    async fn adopt(&self, path: &str) -> Result<(), SshError> {
        let (Store::Sftp(remote) | Store::Scp(remote)) = self else {
            return Ok(());
        };
        if !remote.is_elevated() {
            return Ok(());
        }
        let folder = match path.rsplit_once('/') {
            Some(("", _)) => "/",
            Some((folder, _)) => folder,
            None => ".",
        };
        let command = format!(
            "chown -h \"$(stat -c %u:%g -- {})\" -- {}",
            quote(folder),
            quote(path)
        );
        remote.exec(&command).await.map(drop)
    }

    pub async fn make_dir(&self, path: &str) -> Result<(), SshError> {
        match self {
            Store::Local => tokio::fs::create_dir(path).await.map_err(fail),
            Store::Scp(remote) => {
                let command = format!("mkdir -- {}", quote(path));
                remote.exec(&command).await?;
                self.adopt(path).await
            }
            Store::Sftp(remote) => {
                remote.sftp().await?.create_dir(path).await?;
                self.adopt(path).await
            }
            Store::Ftp(server) => with_ftp!(server, ftp_mkdir(&normalize(path))),
            Store::WebDav(server) => Dav::new(server, &normalize(path))?
                .send(server, "MKCOL", None, &[])
                .await
                .map(drop),
        }
    }

    /// Cambia el nombre sin pisar otro: el llamador comprueba antes que `to` no exista.
    pub async fn rename(&self, from: &str, to: &str) -> Result<(), SshError> {
        match self {
            Store::Local => tokio::fs::rename(from, to).await.map_err(fail),
            Store::Scp(remote) => {
                let command = format!("mv -n -- {} {}", quote(from), quote(to));
                remote.exec(&command).await.map(drop)
            }
            Store::Sftp(remote) => Ok(remote.sftp().await?.rename(from, to).await?),
            Store::Ftp(server) => {
                with_ftp!(server, ftp_rename(&normalize(from), &normalize(to)))
            }
            Store::WebDav(server) => {
                let target = Dav::new(server, &normalize(to))?.url.to_string();
                Dav::new(server, &normalize(from))?
                    .send(
                        server,
                        "MOVE",
                        None,
                        &[("Destination", &target), ("Overwrite", "F")],
                    )
                    .await
                    .map(drop)
            }
        }
    }

    /// Borra un archivo o una carpeta con todo lo que tiene dentro.
    pub async fn remove(&self, path: &str, directory: bool) -> Result<(), SshError> {
        if directory {
            // Se recorre aquí para que todos los destinos borren igual (y sin seguir enlaces).
            let (_, entries) = self.list(path).await?;
            for entry in entries {
                let inner = child(path, &entry.name);
                Box::pin(self.remove(&inner, entry.directory)).await?;
            }
        }
        match self {
            Store::Local => {
                let removed = match directory {
                    true => tokio::fs::remove_dir(path).await,
                    // En Windows un enlace a carpeta se quita como carpeta.
                    false => match tokio::fs::remove_file(path).await {
                        Err(error) => tokio::fs::remove_dir(path).await.map_err(|_| error),
                        done => done,
                    },
                };
                removed.map_err(fail)
            }
            Store::Scp(remote) => {
                let command = if directory { "rmdir" } else { "rm -f" };
                let command = format!("{command} -- {}", quote(path));
                remote.exec(&command).await.map(drop)
            }
            Store::Sftp(remote) => {
                let sftp = remote.sftp().await?;
                match directory {
                    true => Ok(sftp.remove_dir(path).await?),
                    false => Ok(sftp.remove_file(path).await?),
                }
            }
            Store::Ftp(server) => with_ftp!(server, ftp_remove(&normalize(path), directory)),
            Store::WebDav(server) => Dav::new(server, &normalize(path))?
                .send(server, "DELETE", None, &[])
                .await
                .map(drop),
        }
    }
}

struct Partial(std::path::PathBuf);

impl Drop for Partial {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Trae un archivo a `target`; a medias queda como `.pudu-part` y se borra.
pub async fn fetch(
    source: &Store,
    path: &str,
    target: &Path,
    done: Arc<AtomicU64>,
) -> Result<(), SshError> {
    let mut partial = target.as_os_str().to_owned();
    partial.push(".pudu-part");
    let file = File::create_new(&partial).await.map_err(fail)?;
    // Se borra también si la copia se cancela a medias; tras renombrar ya no existe.
    let _guard = Partial(partial.clone().into());
    let mut to = InspectWriter::new(file, move |chunk: &[u8]| {
        done.fetch_add(chunk.len() as u64, Ordering::Relaxed);
    });
    let result = source.download(path, &mut to).await;
    let file = to.into_inner();
    let synced = file.sync_all().await;
    drop(file);
    result.and(synced.map_err(fail))?;
    tokio::fs::rename(&partial, target).await.map_err(fail)
}

/// Copia un archivo o una carpeta de `source` a la carpeta `into` de `target`, sin pisar nada.
/// `done` acumula los bytes copiados.
pub async fn copy(
    source: &Store,
    folder: &str,
    entry: &Entry,
    target: &Store,
    into: &str,
    done: Arc<AtomicU64>,
) -> Result<(), SshError> {
    let name = entry.name.as_str();
    if !safe_name(name) {
        return Err(fail(format!("Nombre de archivo no admitido: {name}")));
    }
    let (_, existing) = target.list(into).await?;
    if existing.iter().any(|e| e.name == name) {
        return Err(fail(format!(
            "«{name}» ya existe en el destino; no se sobrescribe"
        )));
    }
    let (from, to) = (child(folder, name), child(into, name));
    if entry.directory {
        // Copiar una carpeta dentro de sí misma no terminaría nunca.
        let same = matches!((source, target), (Store::Local, Store::Local));
        if same && Path::new(&to).starts_with(&from) {
            return Err(fail("No se puede copiar una carpeta dentro de sí misma"));
        }
        target.make_dir(&to).await?;
        let (_, entries) = source.list(&from).await?;
        for inner in entries {
            Box::pin(copy(source, &from, &inner, target, &to, done.clone())).await?;
        }
        return Ok(());
    }
    match (source, target) {
        (_, Store::Local) => fetch(source, &from, Path::new(&to), done).await,
        (Store::Local, _) => send(Path::new(&from), target, &to, done).await,
        // Entre dos servidores: pasa por un temporal local que se borra solo.
        _ => {
            let temporary = tempfile::tempdir().map_err(fail)?;
            let local = temporary.path().join("copia");
            fetch(source, &from, &local, Arc::default()).await?;
            send(&local, target, &to, done).await
        }
    }
}

async fn send(
    local: &Path,
    target: &Store,
    path: &str,
    done: Arc<AtomicU64>,
) -> Result<(), SshError> {
    let file = File::open(local).await.map_err(fail)?;
    let length = file.metadata().await.map_err(fail)?.len();
    let from = InspectReader::new(file, move |chunk: &[u8]| {
        done.fetch_add(chunk.len() as u64, Ordering::Relaxed);
    });
    target.upload(path, from, length).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn local_copy_rename_and_remove() {
        let root = tempfile::tempdir().unwrap();
        let at = |p: &str| root.path().join(p);
        std::fs::create_dir_all(at("a/sub")).unwrap();
        std::fs::create_dir(at("b")).unwrap();
        std::fs::write(at("a/sub/x.txt"), "hola").unwrap();
        let path = |p: &str| at(p).to_string_lossy().replace('\\', "/");
        let (_, entries) = Store::Local.list(&path("a")).await.unwrap();
        let done = Arc::new(AtomicU64::new(0));
        let run = |into: String| {
            let (entry, folder, done) = (entries[0].clone(), path("a"), done.clone());
            async move { copy(&Store::Local, &folder, &entry, &Store::Local, &into, done).await }
        };
        run(path("b")).await.unwrap();
        assert_eq!(std::fs::read_to_string(at("b/sub/x.txt")).unwrap(), "hola");
        assert_eq!(done.load(Ordering::Relaxed), 4);
        assert!(run(path("b")).await.is_err(), "no debe sobrescribir");
        assert!(
            run(path("a/sub")).await.is_err(),
            "carpeta dentro de sí misma"
        );
        Store::Local
            .rename(&path("b/sub"), &path("b/otra"))
            .await
            .unwrap();
        Store::Local.remove(&path("b/otra"), true).await.unwrap();
        assert!(!at("b/otra").exists() && at("a/sub/x.txt").exists());
    }

    #[test]
    fn shell_paths_are_one_argument() {
        assert_eq!(quote("a'b"), r"'a'\''b'");
        for bad in ["", ".", "..", "../x", "a\\b", "C:x", "a\nb"] {
            assert!(!safe_name(bad), "{bad}");
        }
        assert!(safe_name("informe..final.txt"));
    }

    #[test]
    fn paths_and_webdav_listing() {
        assert_eq!(normalize("/a/b/.."), "/a");
        assert_eq!(normalize("/../.."), "/");
        let xml = r#"<d:multistatus xmlns:d="DAV:">
          <d:response><d:href>/dav/mis%20cosas/</d:href><d:propstat><d:prop>
            <d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response>
          <d:response><d:href>http://h/dav/mis%20cosas/nota%201.txt</d:href><d:propstat><d:prop>
            <d:resourcetype/><d:getcontentlength>12</d:getcontentlength></d:prop></d:propstat></d:response>
          <d:response><d:href>/dav/mis%20cosas/sub/</d:href><d:propstat><d:prop>
            <d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response>
        </d:multistatus>"#;
        let entries = parse_propfind(xml, "/dav/mis%20cosas").unwrap();
        let names: Vec<_> = entries
            .iter()
            .map(|e| (e.name.as_str(), e.directory, e.size))
            .collect();
        assert_eq!(names, [("sub", true, 0), ("nota 1.txt", false, 12)]);
    }
}
