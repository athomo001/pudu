//! Alta y edición de hosts, identidades y grupos.

use gpui_kit::*;
use pudu_core::model::{Env, Group, Id, Identity, Profile, Protocol, Secret, parse_quick};

use super::{Panel, Pudu, is_web_url};

/// `usuario@host:puerto`, con IPv6 entre corchetes.
fn address_of(profile: &Profile) -> String {
    if profile.protocol.is_url() {
        // En WebDAV el usuario se guarda aparte, pero se edita dentro de la URL.
        return match (&profile.user, profile.host.split_once("://")) {
            (Some(user), Some((scheme, rest))) => format!("{scheme}://{user}@{rest}"),
            _ => profile.host.clone(),
        };
    }
    let (scheme, host) = match profile.host.strip_prefix("ftp://") {
        Some(host) => ("ftp://", host),
        None => ("", profile.host.as_str()),
    };
    let user = profile
        .user
        .as_ref()
        .map_or(String::new(), |u| format!("{u}@"));
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let port = profile.port.map_or(String::new(), |p| format!(":{p}"));
    format!("{scheme}{user}{host}{port}")
}

/// Dirección de cada protocolo tal como se guarda en el perfil.
fn parse_for(
    protocol: Protocol,
    address: &str,
    user_optional: bool,
) -> Result<Profile, &'static str> {
    let whole = |host: &str| Profile {
        name: host.to_string(),
        host: host.to_string(),
        ..Profile::default()
    };
    match protocol {
        Protocol::Web => is_web_url(address)
            .then(|| whole(address))
            .ok_or("La URL debe empezar con http:// o https://"),
        Protocol::WebDav => {
            const HELP: &str = "Usa https://usuario@host/ruta, sin la contraseña en la URL";
            if !is_web_url(address) {
                return Err(HELP);
            }
            let (scheme, rest) = address.split_once("://").ok_or(HELP)?;
            let path = rest.find('/').unwrap_or(rest.len());
            let (authority, path) = rest.split_at(path);
            let (user, host) = match authority.rsplit_once('@') {
                Some((user, host)) => (Some(user), host),
                None => (None, authority),
            };
            if host.is_empty() || user.is_some_and(|u| u.contains(':')) {
                return Err(HELP);
            }
            let mut profile = whole(&format!("{scheme}://{host}{path}"));
            profile.name = host.to_string();
            profile.user = user.map(str::to_string);
            Ok(profile)
        }
        Protocol::Database => pudu_core::db::is_address(address)
            .then(|| whole(address))
            .ok_or(
                "Usa postgres://, mysql://, sqlserver:// (sin contraseña en la URL) o sqlite:ruta",
            ),
        Protocol::Ftp => {
            let (scheme, rest) = match address.strip_prefix("ftp://") {
                Some(rest) => ("ftp://", rest),
                None => ("", address.strip_prefix("ftps://").unwrap_or(address)),
            };
            let mut profile = parse_address(rest, true).ok_or("Usa usuario@host o host:puerto")?;
            profile.host = format!("{scheme}{}", profile.host);
            Ok(profile)
        }
        Protocol::Ssh | Protocol::Vnc | Protocol::Rdp => {
            parse_address(address, user_optional || protocol != Protocol::Ssh)
                .ok_or("La dirección debe ser usuario@host o usuario@host:puerto")
        }
    }
}

/// Como `parse_quick`, pero el usuario puede faltar si se hereda.
pub(super) fn parse_address(address: &str, user_optional: bool) -> Option<Profile> {
    if address.contains('@') || !user_optional {
        return parse_quick(address);
    }
    let mut profile = parse_quick(&format!("_@{address}"))?;
    profile.user = None;
    Some(profile)
}

impl Pudu {
    fn host_fields(&self) -> [Entity<gpui_kit::component::input::InputState>; 7] {
        let i = &self.inputs;
        [
            &i.host_name,
            &i.address,
            &i.host_password,
            &i.key_file,
            &i.jump,
            &i.group,
            &i.identity,
        ]
        .map(Clone::clone)
    }

    pub(super) fn reset_host_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for input in self.host_fields() {
            self.set(&input, "", window, cx);
        }
        self.editing = None;
        self.host_env = Env::None;
        self.host_persistent = false;
        self.protocol = Protocol::Ssh;
        self.picking_protocol = false;
    }

    pub(super) fn edit_host(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_host_form(window, cx);
        let Some(data) = self.current_vault().map(|v| &v.data) else {
            return;
        };
        let Some(profile) = data.profile(id) else {
            return;
        };
        let name_of = |jump: Option<Id>| jump.and_then(|j| data.profile(j)).map(|p| p.name.clone());
        let values = [
            profile.name.clone(),
            address_of(profile),
            // Se carga oculta; el ojo del campo la muestra.
            match profile.secret_ref.and_then(|r| data.secrets.get(&r)) {
                Some(Secret::Password(password)) => password.clone(),
                _ => String::new(),
            },
            profile.key_file.clone().unwrap_or_default(),
            name_of(profile.jump).unwrap_or_default(),
            data.groups
                .iter()
                .find(|g| Some(g.id) == profile.group)
                .map(|g| g.name.clone())
                .unwrap_or_default(),
            data.identities
                .iter()
                .find(|i| Some(i.id) == profile.identity)
                .map(|i| i.name.clone())
                .unwrap_or_default(),
        ];
        let persistent = profile.persistent;
        (self.protocol, self.host_env) = (profile.protocol, profile.env);
        self.host_persistent = persistent;
        self.editing = Some(id);
        for (input, value) in self.host_fields().iter().zip(values) {
            self.set(input, &value, window, cx);
        }
        self.panel = Panel::AddHost;
        cx.notify();
    }

    pub(super) fn save_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let [name, address, password, key_file, jump, group, identity] =
            self.host_fields().map(|input| Self::value(&input, cx));
        let (name, address, jump) = (name.trim(), address.trim(), jump.trim());
        let (key_file, group, identity) = (key_file.trim(), group.trim(), identity.trim());
        let (protocol, editing) = (self.protocol, self.editing);
        let (web, ssh) = (protocol == Protocol::Web, protocol == Protocol::Ssh);
        // Por dónde se puede saltar: FTP, WebDAV y Web no van por túnel.
        let tunnels = matches!(
            protocol,
            Protocol::Ssh | Protocol::Database | Protocol::Vnc | Protocol::Rdp
        );
        let Some(data) = self.current_vault().map(|v| &v.data) else {
            return;
        };
        let group = match data.groups.iter().find(|g| g.name == group) {
            Some(found) => Some(found.id),
            None if group.is_empty() => None,
            None => return self.fail(format!("No hay un grupo llamado «{group}»"), cx),
        };
        let identity = match data.identities.iter().find(|i| i.name == identity) {
            Some(found) => Some(found.id),
            None if identity.is_empty() => None,
            None => return self.fail(format!("No hay una identidad llamada «{identity}»"), cx),
        };
        let jump = match data
            .profiles
            .iter()
            .find(|p| p.name == jump && p.protocol == Protocol::Ssh && Some(p.id) != editing)
        {
            Some(found) if tunnels => Some(found.id),
            None if tunnels && !jump.is_empty() => {
                return self.fail(format!("No hay otro host SSH llamado «{jump}»"), cx);
            }
            _ => None,
        };
        let parsed = match parse_for(protocol, address, group.is_some() || identity.is_some()) {
            Ok(parsed) => parsed,
            Err(help) => return self.fail(help, cx),
        };
        let mut profile = editing
            .and_then(|id| data.profile(id).cloned())
            .unwrap_or_default();
        let stored = match profile.secret_ref.and_then(|r| data.secrets.get(&r)) {
            Some(Secret::Password(stored)) => Some(stored.clone()),
            _ => None,
        };
        // Al pasar a una identidad, la contraseña propia que seguía cargada deja de mandar.
        let password = match identity != profile.identity && identity.is_some() {
            true if stored.as_ref() == Some(&password) => String::new(),
            _ => password,
        };
        profile.protocol = protocol;
        profile.name = if name.is_empty() {
            parsed.name
        } else {
            name.to_string()
        };
        (profile.host, profile.port, profile.user) = (parsed.host, parsed.port, parsed.user);
        profile.key_file = (ssh && !key_file.is_empty()).then(|| key_file.to_string());
        (profile.jump, profile.group, profile.identity) = (jump, group, identity);
        profile.env = self.host_env;
        profile.persistent = ssh && self.host_persistent;

        self.edit(|data| {
            // El campo manda sobre una contraseña guardada; una clave importada se conserva.
            let replace = stored.is_some() || !password.is_empty() || web || identity.is_some();
            if replace && let Some(old) = profile.secret_ref.take() {
                data.secrets.remove(&old);
            }
            if !web && !password.is_empty() {
                let secret = data.new_id();
                data.secrets.insert(secret, Secret::Password(password));
                profile.secret_ref = Some(secret);
            }
            match data.profiles.iter_mut().find(|p| p.id == profile.id) {
                Some(old) if editing.is_some() => *old = profile,
                _ => {
                    profile.id = data.new_id();
                    data.profiles.push(profile);
                }
            }
        });
        self.reset_host_form(window, cx);
        self.panel = Panel::Hosts;
        cx.notify();
    }

    pub(super) fn delete_host(&mut self, id: Id, cx: &mut Context<Self>) {
        if self.deleting != Some(id) {
            self.deleting = Some(id);
            return cx.notify();
        }
        self.deleting = None;
        self.edit(|data| data.remove_profile(id));
        cx.notify();
    }

    /// Crea la identidad o actualiza la que tenga ese nombre.
    pub(super) fn save_identity(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let i = &self.inputs;
        let fields = [&i.identity_name, &i.identity_user, &i.identity_password].map(Clone::clone);
        let [name, user, password] = fields.clone().map(|input| Self::value(&input, cx));
        let (name, user) = (name.trim().to_string(), user.trim().to_string());
        if name.is_empty() || user.is_empty() {
            return self.fail("La identidad necesita nombre y usuario", cx);
        }
        self.edit(|data| {
            let index = match data.identities.iter().position(|i| i.name == name) {
                Some(index) => index,
                None => {
                    let id = data.new_id();
                    data.identities.push(Identity {
                        id,
                        name,
                        ..Identity::default()
                    });
                    data.identities.len() - 1
                }
            };
            data.identities[index].user = user;
            if !password.is_empty() {
                let secret = data.identities[index]
                    .secret_ref
                    .unwrap_or_else(|| data.new_id());
                data.secrets.insert(secret, Secret::Password(password));
                data.identities[index].secret_ref = Some(secret);
            }
        });
        for input in &fields {
            self.set(input, "", window, cx);
        }
        cx.notify();
    }

    /// Crea el grupo o actualiza el que tenga ese nombre.
    pub(super) fn save_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let i = &self.inputs;
        let fields = [
            &i.group_name,
            &i.group_user,
            &i.group_port,
            &i.group_identity,
            &i.group_jump,
        ]
        .map(Clone::clone);
        let [name, user, port, identity, jump] = fields
            .clone()
            .map(|input| Self::value(&input, cx).trim().to_string());
        if name.is_empty() {
            return self.fail("El grupo necesita nombre", cx);
        }
        let port = match port.parse::<u16>() {
            Ok(port) if port > 0 => Some(port),
            _ if port.is_empty() => None,
            _ => return self.fail(format!("Puerto inválido «{port}»"), cx),
        };
        let Some(data) = self.current_vault().map(|v| &v.data) else {
            return;
        };
        let identity = match data.identities.iter().find(|i| i.name == identity) {
            Some(found) => Some(found.id),
            None if identity.is_empty() => None,
            None => return self.fail(format!("No hay una identidad llamada «{identity}»"), cx),
        };
        let jump = match data.profiles.iter().find(|p| p.name == jump) {
            Some(found) => Some(found.id),
            None if jump.is_empty() => None,
            None => return self.fail(format!("No hay un host llamado «{jump}»"), cx),
        };
        let env = self.group_env;
        self.edit(|data| {
            let existing = data.groups.iter().find(|g| g.name == name).map(|g| g.id);
            let group = Group {
                id: existing.unwrap_or_else(|| data.new_id()),
                name,
                user: (!user.is_empty()).then_some(user),
                port,
                identity,
                jump,
                env,
            };
            match data.groups.iter_mut().find(|g| g.id == group.id) {
                Some(old) => *old = group,
                None => data.groups.push(group),
            }
        });
        for input in &fields {
            self.set(input, "", window, cx);
        }
        self.group_env = Env::None;
        cx.notify();
    }
}
