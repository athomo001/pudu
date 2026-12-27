//! Un mismo explorador para este equipo, SFTP, SCP, FTP(S) y WebDAV.

use std::io::SeekFrom;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures_util::StreamExt;
use percent_encoding::percent_decode_str;
use suppaftp::list::PosixPexQuery;
use suppaftp::tokio::{AsyncRustlsConnector, AsyncRustlsFtpStream, TokioTlsStream};
use suppaftp::types::FileType;
use tokio::fs::{File, OpenOptions};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt};
use tokio_util::io::{InspectReader, InspectWriter};

use crate::ssh::{Remote, SshError, quote};
use crate::tls;
use russh_sftp::protocol::{FileAttributes, OpenFlags};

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

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    pub name: String,
    pub directory: bool,
    pub size: u64,
    /// Fecha de cambio tal como la da el origen; 0 = desconocida. Solo sirve para comparar.
    pub modified: u64,
    /// Permisos Unix (`0o644`), si el origen los informa.
    pub mode: Option<u32>,
    pub link: bool,
}

/// Qué hacer si el destino ya existe.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Existing {
    Refuse,
    /// Las carpetas se combinan y los archivos se reemplazan.
    Replace,
    /// Al reintentar una carpeta: se combina y se salta lo que ya llegó entero.
    Skip,
}

/// Tres o cuatro cifras octales, como en `chmod`.
pub fn parse_mode(text: &str) -> Option<u32> {
    let text = text.trim();
    let octal = (3..=4).contains(&text.len()) && text.bytes().all(|b| (b'0'..=b'7').contains(&b));
    octal.then(|| u32::from_str_radix(text, 8).ok()).flatten()
}

fn seconds(time: std::io::Result<std::time::SystemTime>) -> u64 {
    time.ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

fn parent(path: &str) -> (&str, &str) {
    match path.rsplit_once('/') {
        Some(("", name)) => ("/", name),
        Some(split) => split,
        None => (".", path),
    }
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
            // MLSD sin `unix.mode` no dice nada de permisos.
            let known = !exact || line.to_ascii_lowercase().contains("unix.mode=");
            (!matches!(file.name(), "." | "..")).then(|| Entry {
                name: file.name().to_string(),
                directory: file.is_directory(),
                size: file.size() as u64,
                modified: seconds(Ok(file.modified())),
                mode: known.then(|| ftp_mode(&file)),
                link: file.is_symlink(),
            })
        })
        .collect();
    let _ = stream.quit().await;
    Ok((current, sorted(entries)))
}

fn ftp_mode(file: &suppaftp::list::File) -> u32 {
    use PosixPexQuery::{Group, Others, Owner};
    [Owner, Group, Others].into_iter().fold(0, |mode, who| {
        let bits = u32::from(file.can_read(who)) * 4
            + u32::from(file.can_write(who)) * 2
            + u32::from(file.can_execute(who));
        mode * 8 + bits
    })
}

async fn ftp_chmod<T: TokioTlsStream + Send>(
    mut stream: Client<T>,
    path: &str,
    mode: u32,
) -> Result<(), SshError> {
    let command = format!("CHMOD {mode:o} {path}");
    stream.site(command).await.map(drop).map_err(fail)
}

async fn ftp_download<T: TokioTlsStream + Send>(
    mut stream: Client<T>,
    path: &str,
    offset: u64,
    to: &mut (impl AsyncWrite + Unpin + Send),
) -> Result<(), SshError> {
    stream.transfer_type(FileType::Binary).await.map_err(fail)?;
    let offset = usize::try_from(offset).map_err(fail)?;
    stream.resume_transfer(offset).await.map_err(fail)?;
    let mut from = stream.retr_as_stream(path).await.map_err(fail)?;
    tokio::io::copy(&mut from, to).await.map_err(fail)?;
    from.finish().await.map_err(fail)?;
    let _ = stream.quit().await;
    Ok(())
}

async fn ftp_upload<T: TokioTlsStream + Send>(
    mut stream: Client<T>,
    path: &str,
    append: bool,
    from: &mut (impl AsyncRead + Unpin + Send),
) -> Result<(), SshError> {
    stream.transfer_type(FileType::Binary).await.map_err(fail)?;
    if append {
        stream.append_file(path, from).await.map_err(fail)?;
    } else {
        stream.put_file(path, from).await.map_err(fail)?;
    }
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
        // La fecha llega como texto: basta con saber si cambió.
        let modified = find("getlastmodified")
            .and_then(|n| n.text())
            .map_or(0, |text| {
                use std::hash::{DefaultHasher, Hash, Hasher};
                let mut hasher = DefaultHasher::new();
                text.trim().hash(&mut hasher);
                hasher.finish()
            });
        entries.push(Entry {
            name: name.to_string(),
            directory: find("collection").is_some(),
            size: find("getcontentlength")
                .and_then(|n| n.text()?.trim().parse().ok())
                .unwrap_or(0),
            modified,
            ..Entry::default()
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
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            Some(data.permissions().mode() & 0o7777)
        };
        #[cfg(not(unix))]
        let mode = None;
        entries.push(Entry {
            name: item.file_name().to_string_lossy().into_owned(),
            directory: data.is_dir(),
            size: if data.is_dir() { 0 } else { data.len() },
            modified: seconds(data.modified()),
            mode,
            link: data.is_symlink(),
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
         if [ -L \"$f\" ]; then t=l; elif [ -d \"$f\" ]; then t=d; else t=f; fi; \
         printf '%s %s %s\\0' $t \"$(stat -c '%a %Y %s' -- \"$f\" 2>/dev/null || echo '- 0 0')\" \"$f\"; done",
        quote(path)
    );
    let text = remote.exec(&command).await?;
    let (current, rest) = text
        .split_once('\n')
        .ok_or_else(|| fail("El servidor no devolvió el listado"))?;
    let entries = rest
        .split_terminator('\0')
        .filter_map(|record| {
            let mut fields = record.splitn(5, ' ');
            let kind = fields.next()?;
            let mode = u32::from_str_radix(fields.next()?, 8).ok();
            let modified = fields.next()?.parse().unwrap_or(0);
            let size: u64 = fields.next()?.parse().unwrap_or(0);
            Some(Entry {
                directory: kind == "d",
                size: if kind == "d" { 0 } else { size },
                name: fields.next()?.to_string(),
                modified,
                mode,
                link: kind == "l",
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

/// `scp` no sabe seguir a medias: el resto se pide y se añade por el shell.
async fn tail_download(
    remote: &Remote,
    path: &str,
    offset: u64,
    to: &mut (impl AsyncWrite + Unpin),
) -> Result<(), SshError> {
    let command = format!("tail -c +{} -- {}", offset + 1, quote(path));
    let mut stream = remote.exec_stream(&command).await?;
    tokio::io::copy(&mut stream, to).await.map_err(fail)?;
    Ok(())
}

async fn append_upload(
    remote: &Remote,
    path: &str,
    from: &mut (impl AsyncRead + Unpin),
) -> Result<(), SshError> {
    let command = format!("cat >> {}", quote(path));
    let mut stream = remote.exec_stream(&command).await?;
    tokio::io::copy(from, &mut stream).await.map_err(fail)?;
    stream.shutdown().await.map_err(fail)?;
    // El canal se cierra cuando `cat` termina de escribir.
    stream.read_to_end(&mut Vec::new()).await.map_err(fail)?;
    Ok(())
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
                    .map(|item| {
                        let data = item.metadata();
                        Entry {
                            name: item.file_name().to_string(),
                            directory: item.file_type().is_dir(),
                            size: data.len(),
                            modified: data.mtime.map_or(0, u64::from),
                            mode: data.permissions.map(|p| p & 0o7777),
                            link: item.file_type().is_symlink(),
                        }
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

    /// Escribe en `to` el archivo a partir del byte `offset`.
    pub async fn download(
        &self,
        path: &str,
        offset: u64,
        to: &mut (impl AsyncWrite + Unpin + Send),
    ) -> Result<(), SshError> {
        match self {
            Store::Local => {
                let mut from = File::open(path).await.map_err(fail)?;
                from.seek(SeekFrom::Start(offset)).await.map_err(fail)?;
                tokio::io::copy(&mut from, to).await.map_err(fail)?;
            }
            Store::Scp(remote) if offset == 0 => scp_download(remote, path, to).await?,
            Store::Scp(remote) => tail_download(remote, path, offset, to).await?,
            Store::Sftp(remote) => {
                let mut from = remote.sftp().await?.open(path).await?;
                from.seek(SeekFrom::Start(offset)).await.map_err(fail)?;
                tokio::io::copy(&mut from, to).await.map_err(fail)?;
            }
            Store::Ftp(server) => with_ftp!(server, ftp_download(&normalize(path), offset, to))?,
            Store::WebDav(server) => {
                let range = format!("bytes={offset}-");
                let headers: &[(&str, &str)] = match offset {
                    0 => &[],
                    _ => &[("Range", &range)],
                };
                let response = Dav::new(server, &normalize(path))?
                    .send(server, "GET", None, headers)
                    .await?;
                // Si ignora el rango y manda todo, se descarta lo que ya está.
                let mut skip = match response.status().as_u16() {
                    206 => 0,
                    _ => offset,
                };
                let mut body = response.bytes_stream();
                while let Some(chunk) = body.next().await {
                    let chunk = chunk.map_err(fail)?;
                    let drop = skip.min(chunk.len() as u64);
                    skip -= drop;
                    to.write_all(&chunk[drop as usize..]).await.map_err(fail)?;
                }
            }
        }
        to.flush().await.map_err(fail)
    }

    /// WebDAV no tiene una forma estándar de continuar una subida.
    fn resumes_upload(&self) -> bool {
        !matches!(self, Store::WebDav(_))
    }

    /// Escribe en `path` (lo que haya se pierde si `offset` es 0; si no, se añade). `from`
    /// ya empieza en `offset` y `length` es el tamaño total.
    pub async fn upload(
        &self,
        path: &str,
        offset: u64,
        mut from: impl AsyncRead + Unpin + Send + Sync + 'static,
        length: u64,
    ) -> Result<(), SshError> {
        match self {
            Store::Local => {
                let mut to = open_part(Path::new(path), offset).await?;
                tokio::io::copy(&mut from, &mut to).await.map_err(fail)?;
                to.flush().await.map_err(fail)?;
            }
            Store::Scp(remote) if offset == 0 => {
                scp_upload(remote, path, &mut from, length).await?
            }
            Store::Scp(remote) => append_upload(remote, path, &mut from).await?,
            Store::Sftp(remote) => {
                let sftp = remote.sftp().await?;
                let mut to = match offset {
                    0 => sftp.create(path).await?,
                    _ => sftp.open_with_flags(path, OpenFlags::WRITE).await?,
                };
                to.seek(SeekFrom::Start(offset)).await.map_err(fail)?;
                tokio::io::copy(&mut from, &mut to).await.map_err(fail)?;
                to.shutdown().await.map_err(fail)?;
            }
            Store::Ftp(server) => {
                with_ftp!(server, ftp_upload(&normalize(path), offset > 0, &mut from))?
            }
            Store::WebDav(server) => {
                let length = length.to_string();
                let stream = tokio_util::io::ReaderStream::new(from);
                Dav::new(server, &normalize(path))?
                    .send(
                        server,
                        "PUT",
                        Some(reqwest::Body::wrap_stream(stream)),
                        &[("Content-Length", &length)],
                    )
                    .await?;
            }
        }
        self.adopt(path).await
    }

    pub fn can_set_mode(&self) -> bool {
        let windows_local = matches!(self, Store::Local) && !cfg!(unix);
        !matches!(self, Store::WebDav(_)) && !windows_local
    }

    pub async fn set_mode(&self, path: &str, mode: u32) -> Result<(), SshError> {
        match self {
            #[cfg(unix)]
            Store::Local => {
                use std::os::unix::fs::PermissionsExt;
                let permissions = std::fs::Permissions::from_mode(mode);
                tokio::fs::set_permissions(path, permissions)
                    .await
                    .map_err(fail)
            }
            #[cfg(not(unix))]
            Store::Local => Err(fail("Este equipo no usa permisos Unix")),
            Store::Scp(remote) => {
                let command = format!("chmod {mode:o} -- {}", quote(path));
                remote.exec(&command).await.map(drop)
            }
            Store::Sftp(remote) => {
                let mut data = FileAttributes::empty();
                data.permissions = Some(mode);
                Ok(remote.sftp().await?.set_metadata(path, data).await?)
            }
            Store::Ftp(server) => with_ftp!(server, ftp_chmod(&normalize(path), mode)),
            Store::WebDav(_) => Err(fail("WebDAV no tiene permisos")),
        }
    }

    /// Pone el archivo ya completo `part` en `to`; `old` es lo que había ahí.
    async fn commit(&self, part: &str, to: &str, old: Option<&Entry>) -> Result<(), SshError> {
        let Some(old) = old else {
            return match self {
                // `mv -n` no avisa si no hizo nada.
                Store::Scp(remote) => {
                    let (part, target) = (quote(part), quote(to));
                    let command = format!("mv -n -- {part} {target} && [ ! -e {part} ]");
                    remote.exec(&command).await?;
                    self.adopt(to).await
                }
                Store::Local if Path::new(to).exists() => {
                    Err(fail("El destino apareció entretanto"))
                }
                _ => {
                    self.rename(part, to).await?;
                    self.adopt(to).await
                }
            };
        };
        // El nuevo conserva los permisos y, como administrador, el dueño del que reemplaza.
        if let Some(mode) = old.mode {
            let changed = self.set_mode(part, mode).await;
            // Muchos servidores FTP no admiten CHMOD.
            if !matches!(self, Store::Ftp(_)) {
                changed?;
            }
        }
        match self {
            Store::Sftp(remote) | Store::Scp(remote) if remote.is_elevated() => {
                let command = format!(
                    "chown \"$(stat -c %u:%g -- {})\" -- {}",
                    quote(to),
                    quote(part)
                );
                remote.exec(&command).await?;
            }
            _ => {}
        }
        match self {
            Store::Local => tokio::fs::rename(part, to).await.map_err(fail),
            Store::Scp(remote) => {
                let command = format!("mv -f -- {} {}", quote(part), quote(to));
                remote.exec(&command).await.map(drop)
            }
            Store::Sftp(remote) => {
                if remote.sftp().await?.posix_rename(part, to).await? {
                    return Ok(());
                }
                self.swap(part, to).await
            }
            Store::Ftp(_) => match self.rename(part, to).await {
                Ok(()) => Ok(()),
                Err(_) => self.swap(part, to).await,
            },
            Store::WebDav(server) => {
                let target = Dav::new(server, &normalize(to))?.url.to_string();
                Dav::new(server, &normalize(part))?
                    .send(
                        server,
                        "MOVE",
                        None,
                        &[("Destination", &target), ("Overwrite", "T")],
                    )
                    .await
                    .map(drop)
            }
        }
    }

    /// Reemplazo en servidores que no pisan al renombrar: el original se aparta, no se borra.
    async fn swap(&self, part: &str, to: &str) -> Result<(), SshError> {
        let old = format!("{to}.pudu-old");
        self.rename(to, &old).await?;
        if let Err(error) = self.rename(part, to).await {
            self.rename(&old, to).await?;
            return Err(error);
        }
        self.remove(&old, false).await
    }

    /// Lo creado como administrador queda con el dueño y el grupo de su carpeta, no de root.
    async fn adopt(&self, path: &str) -> Result<(), SshError> {
        let (Store::Sftp(remote) | Store::Scp(remote)) = self else {
            return Ok(());
        };
        if !remote.is_elevated() {
            return Ok(());
        }
        let folder = parent(path).0;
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

/// Abre el archivo a medias: vacío si `offset` es 0, o para seguir al final.
async fn open_part(path: &Path, offset: u64) -> Result<File, SshError> {
    OpenOptions::new()
        .create(true)
        .write(true)
        .append(offset > 0)
        .truncate(offset == 0)
        .open(path)
        .await
        .map_err(fail)
}

async fn receive(
    source: &Store,
    path: &str,
    part: &Path,
    offset: u64,
    done: Arc<AtomicU64>,
) -> Result<(), SshError> {
    let file = open_part(part, offset).await?;
    let mut to = InspectWriter::new(file, move |chunk: &[u8]| {
        done.fetch_add(chunk.len() as u64, Ordering::Relaxed);
    });
    let result = source.download(path, offset, &mut to).await;
    let file = to.into_inner();
    let synced = file.sync_all().await;
    drop(file);
    result.and(synced.map_err(fail))
}

/// Trae un archivo nuevo a `target`; a medias queda como `.pudu-part` y se borra.
pub async fn fetch(
    source: &Store,
    path: &str,
    target: &Path,
    done: Arc<AtomicU64>,
) -> Result<(), SshError> {
    let mut partial = target.as_os_str().to_owned();
    partial.push(".pudu-part");
    File::create_new(&partial).await.map_err(fail)?;
    // Se borra también si la copia se cancela a medias; tras renombrar ya no existe.
    let _guard = Partial(partial.clone().into());
    receive(source, path, Path::new(&partial), 0, done).await?;
    tokio::fs::rename(&partial, target).await.map_err(fail)
}

/// Nombre del archivo a medias. Lleva tamaño y fecha del original: si este cambia, no se
/// continúa sobre restos de la versión anterior.
fn part_name(entry: &Entry) -> String {
    format!(
        "{}.{:x}-{:x}.pudu-part",
        entry.name, entry.size, entry.modified
    )
}

/// Copia un archivo o una carpeta de `source` a la carpeta `into` de `target`.
/// `done` acumula los bytes copiados. Si se corta, repetir la llamada continúa.
pub async fn copy(
    source: &Store,
    folder: &str,
    entry: &Entry,
    target: &Store,
    into: &str,
    existing: Existing,
    done: Arc<AtomicU64>,
) -> Result<(), SshError> {
    // El listado de la pantalla puede ser viejo: tamaño y fecha se leen ahora.
    let (_, entries) = source.list(folder).await?;
    let entry = entries
        .into_iter()
        .find(|e| e.name == entry.name)
        .ok_or_else(|| fail(format!("«{}» ya no está en el origen", entry.name)))?;
    let (_, there) = target.list(into).await?;
    let plan = Plan {
        source,
        target,
        existing,
        done,
    };
    plan.entry(folder, &entry, into, &there).await
}

/// Lo que no cambia al bajar por las carpetas.
struct Plan<'a> {
    source: &'a Store,
    target: &'a Store,
    existing: Existing,
    done: Arc<AtomicU64>,
}

impl Plan<'_> {
    /// `there` es lo que ya hay en `into`: se lista una vez por carpeta.
    async fn entry(
        &self,
        folder: &str,
        entry: &Entry,
        into: &str,
        there: &[Entry],
    ) -> Result<(), SshError> {
        let &Plan {
            source,
            target,
            existing,
            ref done,
        } = self;
        let name = entry.name.as_str();
        if !safe_name(name) {
            return Err(fail(format!("Nombre de archivo no admitido: {name}")));
        }
        let old = there.iter().find(|e| e.name == name);
        if let Some(old) = old {
            let refused = |why: &str| Err(fail(format!("«{name}» {why}")));
            if existing == Existing::Refuse {
                return refused("ya existe en el destino");
            }
            if old.directory != entry.directory {
                return refused("es carpeta en un lado y archivo en el otro");
            }
            if old.link {
                return refused("es un enlace en el destino; no se reemplaza");
            }
            if existing == Existing::Skip && !entry.directory {
                if old.size != entry.size {
                    return refused("ya existe en el destino y es distinto");
                }
                done.fetch_add(entry.size, Ordering::Relaxed);
                return Ok(());
            }
        }
        let (from, to) = (child(folder, name), child(into, name));
        if entry.directory {
            // Copiar una carpeta dentro de sí misma no terminaría nunca.
            let same = matches!((source, target), (Store::Local, Store::Local));
            if same && Path::new(&to).starts_with(&from) {
                return Err(fail("No se puede copiar una carpeta dentro de sí misma"));
            }
            let inside = match old {
                Some(_) => target.list(&to).await?.1,
                None => {
                    target.make_dir(&to).await?;
                    Vec::new()
                }
            };
            let (_, entries) = source.list(&from).await?;
            for inner in entries {
                Box::pin(self.entry(&from, &inner, &to, &inside)).await?;
            }
            return Ok(());
        }

        let part = part_name(entry);
        let part_path = child(into, &part);
        // Sin fecha, o si es un enlace, no hay cómo saber que los restos son del mismo archivo.
        let resumable = entry.modified != 0
            && !entry.link
            && (matches!(target, Store::Local) || target.resumes_upload());
        let offset = there
            .iter()
            .find(|e| e.name == part && !e.directory && !e.link)
            .map(|e| e.size)
            .filter(|&size| resumable && size <= entry.size)
            .unwrap_or(0);
        done.fetch_add(offset, Ordering::Relaxed);
        if offset == 0 || offset < entry.size {
            match (source, target) {
                (_, Store::Local) => {
                    receive(source, &from, Path::new(&part_path), offset, done.clone()).await?
                }
                (Store::Local, _) => {
                    send(Path::new(&from), target, &part_path, offset, done.clone()).await?
                }
                // Entre dos servidores: pasa por un temporal local que se borra solo.
                _ => {
                    let temporary = tempfile::tempdir().map_err(fail)?;
                    let local = temporary.path().join("copia");
                    fetch(source, &from, &local, Arc::default()).await?;
                    send(&local, target, &part_path, offset, done.clone()).await?
                }
            }
        }
        // Solo al continuar hace falta mirar: una copia entera que se corta ya da error.
        if offset > 0 {
            let (_, after) = target.list(into).await?;
            let arrived = after.iter().find(|e| e.name == part).map_or(0, |e| e.size);
            if arrived < entry.size {
                return Err(fail(format!("«{name}» llegó incompleto")));
            }
        }
        target.commit(&part_path, &to, old).await
    }
}

async fn send(
    local: &Path,
    target: &Store,
    path: &str,
    offset: u64,
    done: Arc<AtomicU64>,
) -> Result<(), SshError> {
    let mut file = File::open(local).await.map_err(fail)?;
    let length = file.metadata().await.map_err(fail)?.len();
    file.seek(SeekFrom::Start(offset)).await.map_err(fail)?;
    let from = InspectReader::new(file, move |chunk: &[u8]| {
        done.fetch_add(chunk.len() as u64, Ordering::Relaxed);
    });
    target.upload(path, offset, from, length).await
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
            async move {
                let how = Existing::Refuse;
                copy(
                    &Store::Local,
                    &folder,
                    &entry,
                    &Store::Local,
                    &into,
                    how,
                    done,
                )
                .await
            }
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

    #[tokio::test]
    async fn replaces_and_resumes() {
        let root = tempfile::tempdir().unwrap();
        let at = |p: &str| root.path().join(p);
        std::fs::create_dir_all(at("a")).unwrap();
        std::fs::create_dir(at("b")).unwrap();
        std::fs::write(at("a/x"), "0123456789").unwrap();
        std::fs::write(at("b/x"), "viejo").unwrap();
        let path = |p: &str| at(p).to_string_lossy().replace('\\', "/");
        let (_, entries) = Store::Local.list(&path("a")).await.unwrap();
        let run = |how| {
            let (entry, from, into) = (entries[0].clone(), path("a"), path("b"));
            let done = Arc::new(AtomicU64::new(0));
            async move {
                let local = Store::Local;
                copy(&local, &from, &entry, &local, &into, how, done.clone()).await?;
                Ok::<_, SshError>(done.load(Ordering::Relaxed))
            }
        };
        let read = || std::fs::read_to_string(at("b/x")).unwrap();
        assert!(run(Existing::Refuse).await.is_err());
        assert!(run(Existing::Skip).await.is_err(), "distinto: no se salta");
        assert_eq!(read(), "viejo");
        // Restos de un intento cortado: solo se copia lo que falta.
        let part = at("b").join(part_name(&entries[0]));
        std::fs::write(&part, "0123").unwrap();
        assert_eq!(run(Existing::Replace).await.unwrap(), 10);
        assert_eq!(read(), "0123456789");
        assert!(!part.exists());
        assert_eq!(run(Existing::Skip).await.unwrap(), 10);
        assert_eq!(parse_mode("644"), Some(0o644));
        assert_eq!(parse_mode("4755"), Some(0o4755));
        for bad in ["", "7", "888", "u+x", "07777"] {
            assert_eq!(parse_mode(bad), None, "{bad}");
        }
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
