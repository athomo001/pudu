//! Importación de `~/.ssh/config`, JSON y CSV. Solo lee; devuelve una vista previa antes de escribir.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::model::{Data, Id, Profile, Protocol, Secret, Tunnel, TunnelKind, parse_destination};

pub struct Entry {
    pub profile: Profile,
    /// Alias del `ProxyJump`, se resuelve al aplicar.
    pub jump: Option<String>,
    pub secret: Option<Secret>,
    /// `*Forward` del bloque; `host` se completa al aplicar.
    pub tunnels: Vec<Tunnel>,
}

#[derive(Default)]
pub struct Preview {
    pub entries: Vec<Entry>,
    pub warnings: Vec<String>,
}

pub fn parse_ssh_config(text: &str) -> Preview {
    let mut preview = Preview::default();
    // Entrada en construcción; `None` dentro de un bloque que no se importa.
    let mut current: Option<Entry> = None;
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line.split_once([' ', '\t', '=']).unwrap_or((line, ""));
        let value = value.trim_matches([' ', '\t', '=', '"']);
        let mut warn = |text: &str| {
            preview
                .warnings
                .push(format!("línea {}: {text}", number + 1))
        };
        match key.to_ascii_lowercase().as_str() {
            "host" => {
                preview.entries.extend(current.take());
                if value.contains(['*', '?', '!', ' ']) || value.is_empty() {
                    warn(&format!(
                        "se omite el bloque «Host {value}» (patrón o varios alias)"
                    ));
                } else {
                    let profile = Profile {
                        name: value.into(),
                        host: value.into(),
                        ..Profile::default()
                    };
                    current = Some(Entry {
                        profile,
                        jump: None,
                        secret: None,
                        tunnels: Vec::new(),
                    });
                }
            }
            "match" => {
                preview.entries.extend(current.take());
                warn("los bloques Match no están soportados");
            }
            other => {
                let Some(entry) = current.as_mut() else {
                    warn(&format!(
                        "«{key}» fuera de un bloque Host importable, se ignora"
                    ));
                    continue;
                };
                match other {
                    "hostname" => entry.profile.host = value.into(),
                    "user" => entry.profile.user = Some(value.into()),
                    "port" => match value.parse() {
                        Ok(port) if port > 0 => entry.profile.port = Some(port),
                        _ => warn(&format!("puerto inválido «{value}»")),
                    },
                    "identityfile" => entry.profile.key_file = Some(value.into()),
                    "proxyjump" if value.contains([',', '@', ':']) => {
                        warn("ProxyJump solo admite el alias de otro Host")
                    }
                    "proxyjump" if value != "none" => entry.jump = Some(value.into()),
                    "proxyjump" => {}
                    "localforward" | "remoteforward" | "dynamicforward" => {
                        let kind = match other {
                            "localforward" => TunnelKind::Local,
                            "remoteforward" => TunnelKind::Remote,
                            _ => TunnelKind::Dynamic,
                        };
                        match forward(&entry.profile.name, kind, value) {
                            Some((tunnel, exposed)) => {
                                if exposed {
                                    warn(&format!("{key}: en Pudu escucha solo en loopback"));
                                }
                                entry.tunnels.push(tunnel);
                            }
                            None => warn(&format!("{key} no soportado: {value}")),
                        }
                    }
                    _ => warn(&format!("directiva no soportada: {key}")),
                }
            }
        }
    }
    preview.entries.extend(current);
    preview
}

/// `[dirección:]puerto [destino:puerto]`. El booleano avisa que pedía escuchar fuera de loopback.
fn forward(host: &str, kind: TunnelKind, value: &str) -> Option<(Tunnel, bool)> {
    let mut parts = value.split_whitespace();
    let listen = parts.next()?;
    let destination = parts.next().unwrap_or_default();
    let (bind, port) = listen.rsplit_once(':').unwrap_or(("", listen));
    let port: u16 = port.parse().ok().filter(|p| *p > 0)?;
    let dynamic = kind == TunnelKind::Dynamic;
    // Sockets Unix y `RemoteForward` como proxy no tienen equivalente.
    if parts.next().is_some()
        || (dynamic != destination.is_empty())
        || (!dynamic && parse_destination(destination).is_none())
    {
        return None;
    }
    let letter = match kind {
        TunnelKind::Local => 'L',
        TunnelKind::Remote => 'R',
        TunnelKind::Dynamic => 'D',
    };
    let tunnel = Tunnel {
        name: format!("{host} {letter} {port}"),
        kind,
        port,
        destination: destination.into(),
        ..Tunnel::default()
    };
    let exposed = !matches!(bind, "" | "localhost" | "127.0.0.1" | "[::1]");
    Some((tunnel, exposed))
}

/// JSON (lista de objetos, o un objeto con `connections`/`hosts`) o CSV con encabezados.
pub fn parse_file(text: &str) -> Result<Preview, String> {
    let text = text.trim_start_matches('\u{feff}').trim_start();
    let (records, root) = if text.starts_with(['{', '[']) {
        let root: Value = serde_json::from_str(text).map_err(|e| format!("JSON inválido: {e}"))?;
        if root.get("cipher").is_some() {
            return Err("El respaldo está cifrado: expórtalo sin cifrar para importarlo".into());
        }
        let list = root
            .as_array()
            .or_else(|| root.get("connections").and_then(Value::as_array))
            .or_else(|| root.get("hosts").and_then(Value::as_array))
            .ok_or("No encuentro una lista de conexiones en el JSON")?;
        (list.clone(), root)
    } else {
        (csv_records(text)?, Value::Null)
    };
    let mut preview = Preview::default();
    let mut ignored = BTreeSet::new();
    for (index, record) in records.iter().enumerate() {
        match entry(record, &root, &records) {
            Ok(found) => preview.entries.push(found),
            Err(why) => preview
                .warnings
                .push(format!("registro {}: {why}", index + 1)),
        }
        let keys = record.as_object().into_iter().flat_map(|o| o.iter());
        ignored.extend(
            keys.filter(|(k, v)| !KNOWN.contains(&k.to_lowercase().as_str()) && filled(v))
                .map(|(k, _)| k.clone()),
        );
    }
    if !ignored.is_empty() {
        let list: Vec<_> = ignored.into_iter().collect();
        preview
            .warnings
            .push(format!("Campos que no se importan: {}", list.join(", ")));
    }
    Ok(preview)
}

const NAME: &[&str] = &["name", "nombre", "label", "title", "alias"];
const HOST: &[&str] = &["host", "hostname", "address", "ip", "server", "servidor"];
const URL: &[&str] = &["url", "webdav_url"];
const PORT: &[&str] = &["port", "puerto"];
const USER: &[&str] = &["username", "user", "usuario", "login"];
const PASSWORD: &[&str] = &["password", "contraseña", "contrasena", "clave"];
const KIND: &[&str] = &["connection_type", "protocol", "protocolo", "type", "tipo"];
const NOTES: &[&str] = &["notes", "notas", "description", "descripcion"];
/// Todo lo que se lee; el resto se informa como no importado.
const KNOWN: &[&str] = &[
    "name",
    "nombre",
    "label",
    "title",
    "alias",
    "host",
    "hostname",
    "address",
    "ip",
    "server",
    "servidor",
    "url",
    "webdav_url",
    "web_secure",
    "port",
    "puerto",
    "username",
    "user",
    "usuario",
    "login",
    "password",
    "contraseña",
    "contrasena",
    "clave",
    "connection_type",
    "protocol",
    "protocolo",
    "type",
    "tipo",
    "notes",
    "notas",
    "description",
    "descripcion",
    "private_key",
    "passphrase",
    "key_file",
    "identity_file",
    "jump_hosts",
    "_eid",
    "_identity_eid",
    "_key_eid",
    "auth_type",
];

fn filled(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        _ => true,
    }
}

/// Primer campo con valor entre los alias, sin distinguir mayúsculas.
fn field(record: &Value, names: &[&str]) -> Option<String> {
    let object = record.as_object()?;
    names.iter().find_map(|name| {
        let (_, value) = object.iter().find(|(k, _)| k.to_lowercase() == *name)?;
        match value {
            Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    })
}

/// Elemento de `root[list]` al que apunta `record[link]` (formato de paquete con referencias).
fn linked<'a>(root: &'a Value, list: &str, record: &Value, link: &str) -> Option<&'a Value> {
    let id = record.get(link)?.as_str()?;
    let items = root.get(list)?.as_array()?;
    items
        .iter()
        .find(|i| i.get("_eid").and_then(Value::as_str) == Some(id))
}

fn display_name(record: &Value) -> Option<String> {
    field(record, NAME)
        .or_else(|| field(record, HOST))
        .or_else(|| field(record, URL))
        .map(|s| s.trim().to_string())
}

fn entry(record: &Value, root: &Value, all: &[Value]) -> Result<Entry, String> {
    let kind = field(record, KIND)
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    let protocol = match kind.as_str() {
        "" | "ssh" | "sftp" | "ssh / sftp" | "ssh/sftp" => Protocol::Ssh,
        "ftp" | "ftps" => Protocol::Ftp,
        "webdav" => Protocol::WebDav,
        "web" | "http" | "https" => Protocol::Web,
        "database" | "db" | "mysql" | "postgres" | "postgresql" => Protocol::Database,
        "vnc" => Protocol::Vnc,
        "rdp" => Protocol::Rdp,
        other => return Err(format!("protocolo «{other}» no soportado")),
    };
    let port = match field(record, PORT) {
        None => None,
        Some(text) => match text.trim().parse::<u16>() {
            Ok(port) => (port > 0).then_some(port),
            Err(_) => return Err(format!("puerto inválido «{text}»")),
        },
    };
    let url = field(record, URL);
    let mut host = match protocol {
        Protocol::Web | Protocol::WebDav => url.or_else(|| field(record, HOST)),
        _ => field(record, HOST),
    }
    .ok_or("falta el host")?
    .trim()
    .to_string();
    if protocol == Protocol::Web && !host.contains("://") {
        let secure =
            record.get("web_secure").and_then(Value::as_bool) != Some(false) && kind != "http";
        let scheme = if secure { "https" } else { "http" };
        let suffix = port.map_or(String::new(), |p| format!(":{p}"));
        host = format!("{scheme}://{host}{suffix}");
    }
    let identity = linked(root, "identities", record, "_identity_eid");
    let key = linked(root, "keys", record, "_key_eid")
        .or_else(|| identity.and_then(|i| linked(root, "keys", i, "_key_eid")));
    let inherited = |names: &[&str]| field(record, names).or_else(|| field(identity?, names));
    let pem = field(record, &["private_key"]).or_else(|| field(key?, &["private_key"]));
    let secret = match pem {
        Some(pem) => Some(Secret::PrivateKey {
            pem,
            passphrase: field(record, &["passphrase"]).or_else(|| field(key?, &["passphrase"])),
        }),
        None => inherited(PASSWORD).map(Secret::Password),
    };
    let jumps = record.get("jump_hosts").and_then(Value::as_array);
    let jump = match jumps.map(Vec::as_slice) {
        None | Some([]) => None,
        // Solo un salto que apunte a otra conexión del mismo archivo.
        Some([one]) => Some(
            one.get("_connection_eid")
                .and_then(Value::as_str)
                .and_then(|id| {
                    all.iter()
                        .find(|r| r.get("_eid").and_then(Value::as_str) == Some(id))
                })
                .and_then(display_name)
                .ok_or("el salto no apunta a otra conexión del archivo")?,
        ),
        Some(_) => return Err("cadena de varios saltos no soportada".into()),
    };
    Ok(Entry {
        profile: Profile {
            protocol,
            name: display_name(record).unwrap_or_else(|| host.clone()),
            host,
            port,
            user: inherited(USER),
            notes: field(record, NOTES).unwrap_or_default(),
            key_file: field(record, &["key_file", "identity_file"]),
            ..Profile::default()
        },
        jump,
        secret,
        tunnels: Vec::new(),
    })
}

/// CSV con comillas y saltos de línea dentro de campos; separador `,`, `;` o tabulador.
fn csv_records(text: &str) -> Result<Vec<Value>, String> {
    let header = text.lines().next().unwrap_or_default();
    let delimiter = [',', ';', '\t']
        .into_iter()
        .max_by_key(|d| header.matches(*d).count())
        .unwrap_or(',');
    let (mut rows, mut row, mut cell, mut quoted) = (Vec::new(), Vec::new(), String::new(), false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => cell.extend(chars.next()),
            '"' if quoted => quoted = false,
            '"' if cell.is_empty() => quoted = true,
            c if c == delimiter && !quoted => row.push(std::mem::take(&mut cell)),
            '\n' if !quoted => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
            }
            '\r' if !quoted => {}
            c => cell.push(c),
        }
    }
    if quoted {
        return Err("CSV inválido: hay comillas sin cerrar".into());
    }
    row.push(cell);
    rows.push(row);
    let mut rows = rows
        .into_iter()
        .filter(|r| r.iter().any(|c| !c.trim().is_empty()));
    let headers: Vec<String> = rows
        .next()
        .ok_or("El archivo está vacío")?
        .iter()
        .map(|h| h.trim().to_lowercase())
        .collect();
    if !headers
        .iter()
        .any(|h| HOST.contains(&h.as_str()) || URL.contains(&h.as_str()))
    {
        return Err(format!(
            "El CSV necesita una columna «host» o «url»; tiene: {}",
            headers.join(", ")
        ));
    }
    Ok(rows
        .map(|r| {
            Value::Object(
                headers
                    .iter()
                    .cloned()
                    .zip(r.into_iter().map(Value::String))
                    .collect(),
            )
        })
        .collect())
}

/// Agrega las entradas al vault; no pisa un perfil con igual nombre y host. Devuelve las agregadas.
pub fn apply(data: &mut Data, preview: &mut Preview) -> usize {
    let mut added = Vec::new();
    for entry in &preview.entries {
        let existing = data
            .profiles
            .iter()
            .find(|p| p.name == entry.profile.name && p.host == entry.profile.host)
            .map(|p| p.id);
        if let Some(id) = existing {
            // Quien ya importó sus hosts puede traer ahora los túneles.
            add_tunnels(data, id, &entry.tunnels);
            preview.warnings.push(format!(
                "«{}» ya existe, no se modifica",
                entry.profile.name
            ));
            continue;
        }
        let id = data.new_id();
        let secret_ref = entry.secret.as_ref().map(|secret| {
            let secret_id = data.new_id();
            data.secrets.insert(secret_id, secret.clone());
            secret_id
        });
        data.profiles.push(Profile {
            id,
            secret_ref,
            ..entry.profile.clone()
        });
        add_tunnels(data, id, &entry.tunnels);
        added.push((id, entry.jump.as_deref()));
    }
    for (id, jump) in &added {
        let Some(alias) = jump else { continue };
        let target = data
            .profiles
            .iter()
            .find(|p| p.name == *alias)
            .map(|p| p.id);
        if target.is_none() {
            preview
                .warnings
                .push(format!("ProxyJump «{alias}» no encontrado"));
        }
        if let Some(profile) = data.profiles.iter_mut().find(|p| p.id == *id) {
            profile.jump = target;
        }
    }
    added.len()
}

fn add_tunnels(data: &mut Data, host: Id, tunnels: &[Tunnel]) {
    for tunnel in tunnels {
        let same = |t: &Tunnel| {
            t.host == host
                && t.kind == tunnel.kind
                && t.port == tunnel.port
                && t.destination == tunnel.destination
        };
        if !data.tunnels.iter().any(same) {
            let id = data.new_id();
            data.tunnels.push(Tunnel {
                id,
                host,
                ..tunnel.clone()
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_forwards_once() {
        let text = "Host db\n  LocalForward 5433 localhost:5432\n  DynamicForward 0.0.0.0:1080\n\
                    \x20 RemoteForward 9000 [::1]:3000\n  RemoteForward 9001\n";
        let mut preview = parse_ssh_config(text);
        assert_eq!(preview.warnings.len(), 2, "{:?}", preview.warnings);
        let mut data = Data::default();
        apply(&mut data, &mut preview);
        apply(&mut data, &mut preview);
        let found: Vec<_> = data.tunnels.iter().map(|t| (t.kind, t.port)).collect();
        assert_eq!(
            found,
            [
                (TunnelKind::Local, 5433),
                (TunnelKind::Dynamic, 1080),
                (TunnelKind::Remote, 9000)
            ]
        );
        assert!(data.tunnels.iter().all(|t| t.host == data.profiles[0].id));
    }

    #[test]
    fn imports_with_jump_and_reports_omissions() {
        let text = "Host bastion\n  HostName 1.2.3.4\n  User ops\n\
                    Host db\n  Port=2222\n  ProxyJump bastion\n  ForwardAgent yes\n\
                    Host *\n  User nadie\n";
        let mut preview = parse_ssh_config(text);
        let mut data = Data::default();
        assert_eq!(apply(&mut data, &mut preview), 2);
        assert_eq!(data.profiles[1].port, Some(2222));
        assert_eq!(data.profiles[1].jump, Some(data.profiles[0].id));
        assert_eq!(data.profiles[0].user.as_deref(), Some("ops"));
        assert_eq!(preview.warnings.len(), 3, "{:?}", preview.warnings);
        assert_eq!(apply(&mut data, &mut preview), 0, "no duplica");
    }

    #[test]
    fn imports_csv_with_semicolons_quotes_and_secrets() {
        let text = "\u{feff}Name;Host;Port;Username;Password;Protocol;Color\r\n\
                    web;10.0.0.1;22;ana;\"a;b\"\"c\";ssh;rojo\r\n\
                    web;10.0.0.2;;ana;;rdp;\r\n\
                    malo;h;99999;;;;\r\n";
        let mut preview = parse_file(text).unwrap();
        let mut data = Data::default();
        assert_eq!(apply(&mut data, &mut preview), 2, "{:?}", preview.warnings);
        assert_eq!(data.profiles[1].protocol, Protocol::Rdp);
        let secret = data.profiles[0]
            .secret_ref
            .and_then(|r| data.secrets.get(&r));
        assert!(matches!(secret, Some(Secret::Password(p)) if p == "a;b\"c"));
        assert_eq!(preview.warnings.len(), 2, "{:?}", preview.warnings);
        assert!(parse_file("a,b\n1,2").is_err());
    }

    #[test]
    fn imports_json_bundle_with_references() {
        let text = r#"{"version":1,
          "identities":[{"_eid":"i","username":"root","password":"x"}],
          "connections":[
            {"_eid":"a","name":"salto","host":"1.1.1.1","port":22,"_identity_eid":"i","tags":[]},
            {"name":"db","host":"10.0.0.2","username":"pg",
             "jump_hosts":[{"_connection_eid":"a"}]},
            {"name":"panel","host":"p.local","port":8443,"connection_type":"web"},
            {"name":"puerto","connection_type":"serial"}]}"#;
        let mut preview = parse_file(text).unwrap();
        let mut data = Data::default();
        assert_eq!(apply(&mut data, &mut preview), 3, "{:?}", preview.warnings);
        assert_eq!(data.profiles[0].user.as_deref(), Some("root"));
        assert_eq!(data.profiles[1].jump, Some(data.profiles[0].id));
        assert_eq!(data.profiles[2].host, "https://p.local:8443");
        assert_eq!(data.secrets.len(), 1);
    }
}
