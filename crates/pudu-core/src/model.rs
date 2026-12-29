//! Contenido de un vault. Todo esto se guarda cifrado.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

pub type Id = u64;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Data {
    pub name: String,
    pub profiles: Vec<Profile>,
    pub identities: Vec<Identity>,
    pub groups: Vec<Group>,
    /// Secretos referenciados por `secret_ref`; los perfiles nunca los llevan dentro.
    pub secrets: BTreeMap<Id, Secret>,
    /// `host:puerto` -> clave pública del servidor en formato OpenSSH.
    pub known_hosts: BTreeMap<String, String>,
    pub snippets: Vec<Snippet>,
    pub tunnels: Vec<Tunnel>,
    pub(crate) next_id: Id,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Protocol {
    #[default]
    Ssh,
    Ftp,
    WebDav,
    Web,
    Database,
    Vnc,
    Rdp,
}

impl Protocol {
    pub const ALL: [Protocol; 7] = [
        Protocol::Ssh,
        Protocol::Ftp,
        Protocol::WebDav,
        Protocol::Web,
        Protocol::Database,
        Protocol::Vnc,
        Protocol::Rdp,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Protocol::Ssh => "SSH / SFTP",
            Protocol::Ftp => "FTP",
            Protocol::WebDav => "WebDAV",
            Protocol::Web => "Web (HTTP/HTTPS)",
            Protocol::Database => "Base de datos",
            Protocol::Vnc => "VNC (escritorio remoto)",
            Protocol::Rdp => "RDP (escritorio remoto)",
        }
    }

    /// La dirección es una URL completa y no `usuario@host:puerto`.
    pub fn is_url(self) -> bool {
        matches!(self, Protocol::Web | Protocol::WebDav | Protocol::Database)
    }

    pub fn default_port(self) -> u16 {
        match self {
            Protocol::Ftp => 21,
            Protocol::Vnc => 5900,
            Protocol::Rdp => 3389,
            _ => 22,
        }
    }
}

/// Entorno del host: se muestra con color y texto para no confundir producción.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Env {
    #[default]
    None,
    Production,
    Testing,
    Development,
}

impl Env {
    pub const ALL: [Env; 4] = [Env::None, Env::Production, Env::Testing, Env::Development];

    pub fn label(self) -> &'static str {
        match self {
            Env::None => "Sin entorno",
            Env::Production => "Producción",
            Env::Testing => "Pruebas",
            Env::Development => "Desarrollo",
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Snippet {
    pub id: Id,
    pub name: String,
    pub command: String,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum TunnelKind {
    /// `ssh -L`: un puerto de este equipo llega al destino a través del host.
    #[default]
    Local,
    /// `ssh -R`: un puerto del host llega al destino a través de este equipo.
    Remote,
    /// `ssh -D`: proxy SOCKS5 en este equipo que sale por el host.
    Dynamic,
}

/// Regla de túnel guardada.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Tunnel {
    pub id: Id,
    pub name: String,
    pub kind: TunnelKind,
    /// Perfil SSH por el que pasa.
    pub host: Id,
    /// Puerto que escucha; 0 = automático.
    pub port: u16,
    /// `host:puerto`; vacío en [`TunnelKind::Dynamic`].
    pub destination: String,
}

/// Lo que identifica a un grupo: «Producción» y « PRODUCCION » son el mismo.
pub fn group_key(name: &str) -> String {
    let words = name.split_whitespace().collect::<Vec<_>>().join(" ");
    words
        .to_lowercase()
        .chars()
        // Tildes sueltas (texto descompuesto, como el de macOS).
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c) || *c == '\u{303}')
        .map(|c| match c {
            'á' => 'a',
            'é' => 'e',
            'í' => 'i',
            'ó' => 'o',
            'ú' | 'ü' => 'u',
            c => c,
        })
        .collect()
}

/// `host:puerto`, con IPv6 entre corchetes.
pub fn parse_destination(text: &str) -> Option<(String, u16)> {
    let (host, port) = text.trim().rsplit_once(':')?;
    let port = port.parse().ok().filter(|p| *p > 0)?;
    let host = host.trim_matches(['[', ']']);
    (!host.is_empty()).then(|| (host.to_string(), port))
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub id: Id,
    pub protocol: Protocol,
    pub notes: String,
    pub name: String,
    pub host: String,
    pub port: Option<u16>,
    pub user: Option<String>,
    pub identity: Option<Id>,
    pub secret_ref: Option<Id>,
    /// Clave privada en un archivo local (por ejemplo, importada de `~/.ssh/config`).
    pub key_file: Option<String>,
    pub group: Option<Id>,
    /// Perfil por el que se salta (ProxyJump).
    pub jump: Option<Id>,
    pub env: Env,
    pub favorite: bool,
    /// Segundos Unix de la última conexión; 0 = nunca.
    pub last_used: u64,
    /// Identificador de `/etc/os-release` (o `windows`), detectado al conectar.
    pub os: String,
    /// La terminal vive en `tmux` en el host y sobrevive a la desconexión.
    pub persistent: bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Identity {
    pub id: Id,
    pub name: String,
    pub user: String,
    pub secret_ref: Option<Id>,
}

/// Configuración heredable; el valor del perfil prevalece.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Group {
    pub id: Id,
    pub name: String,
    pub port: Option<u16>,
    pub user: Option<String>,
    pub identity: Option<Id>,
    pub jump: Option<Id>,
    pub env: Env,
}

#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub enum Secret {
    Password(String),
    PrivateKey {
        pem: String,
        passphrase: Option<String>,
    },
}

/// Perfil con la herencia ya aplicada.
pub struct Target {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub secret: Option<Secret>,
    pub key_file: Option<String>,
}

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum ModelError {
    #[error("el perfil no existe")]
    Missing,
    #[error("los saltos forman un ciclo")]
    JumpCycle,
    #[error("falta el host")]
    NoHost,
    #[error("falta el usuario para {0}")]
    NoUser(String),
}

impl Data {
    pub fn new_id(&mut self) -> Id {
        self.next_id += 1;
        self.next_id
    }

    pub fn profile(&self, id: Id) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    /// El entorno del host o, si no tiene, el de su grupo.
    pub fn env_of(&self, profile: &Profile) -> Env {
        match profile.env {
            Env::None => self.group_of(profile).map_or(Env::None, |g| g.env),
            env => env,
        }
    }

    /// Quita un host, su secreto propio y las referencias que apuntaban a él.
    pub fn remove_profile(&mut self, id: Id) {
        if let Some(secret) = self.profile(id).and_then(|p| p.secret_ref) {
            self.secrets.remove(&secret);
        }
        self.profiles.retain(|p| p.id != id);
        self.tunnels.retain(|t| t.host != id);
        let jumps = self.profiles.iter_mut().map(|p| &mut p.jump);
        for jump in jumps.chain(self.groups.iter_mut().map(|g| &mut g.jump)) {
            if *jump == Some(id) {
                *jump = None;
            }
        }
    }

    /// Copia un host con su propio secreto, para que borrar uno no afecte al otro.
    pub fn duplicate_profile(&mut self, id: Id) {
        let Some(mut copy) = self.profile(id).cloned() else {
            return;
        };
        copy.id = self.new_id();
        copy.name = format!("{} (copia)", copy.name);
        copy.last_used = 0;
        if let Some(secret) = copy.secret_ref.and_then(|r| self.secrets.get(&r).cloned()) {
            let secret_id = self.new_id();
            self.secrets.insert(secret_id, secret);
            copy.secret_ref = Some(secret_id);
        }
        self.profiles.push(copy);
    }

    pub fn remove_identity(&mut self, id: Id) {
        let owned = self.identities.iter().find(|i| i.id == id);
        if let Some(secret) = owned.and_then(|i| i.secret_ref) {
            self.secrets.remove(&secret);
        }
        self.identities.retain(|i| i.id != id);
        let used = self.profiles.iter_mut().map(|p| &mut p.identity);
        for identity in used.chain(self.groups.iter_mut().map(|g| &mut g.identity)) {
            if *identity == Some(id) {
                *identity = None;
            }
        }
    }

    /// Sin distinguir mayúsculas, tildes ni espacios de más (ver [`group_key`]).
    pub fn group_named(&self, name: &str) -> Option<&Group> {
        let key = group_key(name);
        self.groups.iter().find(|g| group_key(&g.name) == key)
    }

    /// El grupo con ese nombre; si no existe, lo crea. `None` si va en blanco.
    pub fn group_or_create(&mut self, name: &str) -> Option<Id> {
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        if name.is_empty() {
            return None;
        }
        if let Some(group) = self.group_named(&name) {
            return Some(group.id);
        }
        let id = self.new_id();
        self.groups.push(Group {
            id,
            name,
            ..Group::default()
        });
        Some(id)
    }

    pub fn remove_group(&mut self, id: Id) {
        self.groups.retain(|g| g.id != id);
        for profile in self.profiles.iter_mut().filter(|p| p.group == Some(id)) {
            profile.group = None;
        }
    }

    fn group_of(&self, profile: &Profile) -> Option<&Group> {
        self.groups.iter().find(|g| Some(g.id) == profile.group)
    }

    fn target(&self, profile: &Profile) -> Result<Target, ModelError> {
        if profile.host.trim().is_empty() {
            return Err(ModelError::NoHost);
        }
        let group = self.group_of(profile);
        let identity_id = profile.identity.or(group.and_then(|g| g.identity));
        let identity = self.identities.iter().find(|i| Some(i.id) == identity_id);
        let ssh = profile.protocol == Protocol::Ssh;
        let user = profile
            .user
            .clone()
            .or_else(|| identity.map(|i| i.user.clone()))
            .or_else(|| group.and_then(|g| g.user.clone()))
            .filter(|u| !u.is_empty());
        // VNC, las URL y FTP anónimo pueden no llevar usuario.
        let user = match user {
            Some(user) => user,
            None if ssh => return Err(ModelError::NoUser(profile.name.clone())),
            None => String::new(),
        };
        let secret_ref = profile.secret_ref.or(identity.and_then(|i| i.secret_ref));
        Ok(Target {
            host: profile.host.clone(),
            // El puerto del grupo es de SSH: no vale para otros protocolos.
            port: profile
                .port
                .or(group.and_then(|g| g.port).filter(|_| ssh))
                .unwrap_or(profile.protocol.default_port()),
            user,
            secret: secret_ref.and_then(|r| self.secrets.get(&r).cloned()),
            key_file: profile.key_file.clone(),
        })
    }

    /// Cadena a recorrer: primero el salto más externo, al final el destino.
    pub fn route(&self, id: Id) -> Result<Vec<Target>, ModelError> {
        let mut seen = Vec::new();
        let mut next = Some(id);
        let mut route = Vec::new();
        while let Some(id) = next {
            if seen.contains(&id) {
                return Err(ModelError::JumpCycle);
            }
            seen.push(id);
            let profile = self.profile(id).ok_or(ModelError::Missing)?;
            route.push(self.target(profile)?);
            next = profile.jump.or(self.group_of(profile).and_then(|g| g.jump));
        }
        route.reverse();
        Ok(route)
    }
}

/// Conexión rápida: `[ssh://]usuario@host[:puerto]`, con IPv6 entre corchetes.
pub fn parse_quick(input: &str) -> Option<Profile> {
    let input = input.trim();
    let rest = input.strip_prefix("ssh://").unwrap_or(input);
    let (user, address) = rest.rsplit_once('@')?;
    let (host, port) = if let Some(v6) = address.strip_prefix('[') {
        let (host, tail) = v6.split_once(']')?;
        match tail {
            "" => (host, None),
            _ => (host, Some(tail.strip_prefix(':')?)),
        }
    } else {
        match address.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (address, None),
        }
    };
    let port = match port {
        Some(p) => Some(p.parse().ok().filter(|p| *p > 0)?),
        None => None,
    };
    let invalid = |s: &str| {
        s.is_empty()
            || s.chars()
                .any(|c| c.is_whitespace() || c.is_control() || c == '/')
    };
    if invalid(user) || invalid(host) {
        return None;
    }
    Some(Profile {
        name: host.into(),
        host: host.into(),
        user: Some(user.into()),
        port,
        ..Profile::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_connect() {
        let p = parse_quick(" ssh://root@web.local:2222 ").unwrap();
        assert_eq!(
            (p.user.as_deref(), p.host.as_str(), p.port),
            (Some("root"), "web.local", Some(2222))
        );
        assert_eq!(parse_quick("a@[::1]:22").unwrap().host, "::1");
        for bad in [
            "web.local",
            "@host",
            "u@",
            "u@host:0",
            "u@host:99999",
            "u@ho st",
            "rdp://u@h",
        ] {
            assert!(parse_quick(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn destinations() {
        assert_eq!(parse_destination(" [::1]:80 "), Some(("::1".into(), 80)));
        for bad in ["host", ":80", "host:0", "host:70000"] {
            assert_eq!(parse_destination(bad), None, "{bad}");
        }
    }

    #[test]
    fn route_inherits_and_detects_cycles() {
        let mut data = Data::default();
        data.secrets.insert(9, Secret::Password("s".into()));
        data.identities.push(Identity {
            id: 1,
            user: "ops".into(),
            secret_ref: Some(9),
            ..Default::default()
        });
        data.groups.push(Group {
            id: 2,
            port: Some(2200),
            identity: Some(1),
            jump: None,
            ..Default::default()
        });
        data.profiles.push(Profile {
            id: 3,
            host: "bastion".into(),
            user: Some("jump".into()),
            ..Default::default()
        });
        data.profiles.push(Profile {
            id: 4,
            host: "db".into(),
            group: Some(2),
            jump: Some(3),
            ..Default::default()
        });
        let route = data.route(4).unwrap();
        assert_eq!(route[0].host, "bastion");
        assert_eq!((route[1].user.as_str(), route[1].port), ("ops", 2200));
        assert!(route[1].secret.is_some());
        data.profiles[0].jump = Some(4);
        assert_eq!(data.route(4).err(), Some(ModelError::JumpCycle));
    }

    #[test]
    fn duplicate_and_remove_keep_secrets_and_references_consistent() {
        let mut data = Data::default();
        data.secrets.insert(1, Secret::Password("x".into()));
        data.next_id = 10;
        data.groups.push(Group {
            id: 2,
            env: Env::Production,
            ..Group::default()
        });
        data.profiles.push(Profile {
            id: 3,
            secret_ref: Some(1),
            group: Some(2),
            ..Profile::default()
        });
        data.duplicate_profile(3);
        assert_eq!(data.secrets.len(), 2);
        assert_eq!(data.env_of(&data.profiles[1]), Env::Production);
        data.profiles[1].jump = Some(3);
        data.tunnels.push(Tunnel {
            host: 3,
            ..Tunnel::default()
        });
        data.remove_profile(3);
        assert!(data.tunnels.is_empty());
        assert_eq!(data.profiles[0].jump, None);
        assert_eq!(data.secrets.len(), 1);
        let name = data.groups[0].name.clone();
        assert!(data.group_named(&name.to_uppercase()).is_some());
        assert!(data.group_named(&name.to_lowercase()).is_some());
        let groups = data.groups.len();
        let id = data.group_or_create("  Área   Común ");
        assert_eq!(data.group_or_create("AREA COMUN"), id);
        assert_eq!(data.group_or_create("   "), None);
        assert_eq!(data.groups.len(), groups + 1);
        assert_ne!(group_key("año"), group_key("ano"));
        data.remove_group(2);
        assert_eq!(data.profiles[0].group, None);
    }
}
