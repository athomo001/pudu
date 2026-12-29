//! Alta y edición de hosts, identidades y grupos.

use gpui_kit::*;
use pudu_core::model::{Data, Env, Group, Id, Identity, Profile, Protocol, Secret, parse_quick};

use super::{Panel, Pudu, is_web_url};

/// Las URL se editan enteras; en WebDAV el usuario se guarda aparte, pero va dentro.
fn url_of(profile: &Profile) -> String {
    match (&profile.user, profile.host.split_once("://")) {
        (Some(user), Some((scheme, rest))) => format!("{scheme}://{user}@{rest}"),
        _ => profile.host.clone(),
    }
}

/// Junta los campos separados en `usuario@host:puerto`, con IPv6 entre corchetes.
fn join_address(user: &str, host: &str, port: &str) -> String {
    let (scheme, host) = ["ftp://", "ftps://"]
        .into_iter()
        .find_map(|s| Some((s, host.strip_prefix(s)?)))
        .unwrap_or(("", host));
    let user = match user {
        "" => String::new(),
        user => format!("{user}@"),
    };
    // Un solo «:» es `host:puerto` escrito junto; dos o más, IPv6.
    let host = if host.matches(':').count() > 1 && !host.contains('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let port = match port {
        "" => String::new(),
        port => format!(":{port}"),
    };
    format!("{scheme}{user}{host}{port}")
}

/// Un host del formulario, aún sin guardar.
#[derive(Clone)]
pub(super) struct Draft {
    editing: Option<Id>,
    profile: Profile,
    password: String,
    /// Grupo escrito que aún no existe: se crea al guardar.
    new_group: String,
}

impl Draft {
    pub(super) fn is_web(&self) -> bool {
        self.profile.protocol == Protocol::Web
    }

    /// Lo escribe en `data` y devuelve su id.
    pub(super) fn apply(&self, data: &mut Data) -> Id {
        let mut profile = self.profile.clone();
        if profile.group.is_none() {
            profile.group = data.group_or_create(&self.new_group);
        }
        let web = profile.protocol == Protocol::Web;
        let stored = matches!(
            profile.secret_ref.and_then(|r| data.secrets.get(&r)),
            Some(Secret::Password(_))
        );
        // El campo manda sobre una contraseña guardada; una clave importada se conserva.
        let replace = stored || !self.password.is_empty() || web || profile.identity.is_some();
        if replace && let Some(old) = profile.secret_ref.take() {
            data.secrets.remove(&old);
        }
        if !web && !self.password.is_empty() {
            let secret = data.new_id();
            data.secrets
                .insert(secret, Secret::Password(self.password.clone()));
            profile.secret_ref = Some(secret);
        }
        match data.profiles.iter_mut().find(|p| p.id == profile.id) {
            Some(old) if self.editing.is_some() => {
                let id = profile.id;
                *old = profile;
                id
            }
            _ => {
                profile.id = data.new_id();
                let id = profile.id;
                data.profiles.push(profile);
                id
            }
        }
    }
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
                .ok_or("Revisa el usuario, el host y el puerto")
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
    fn host_fields(&self) -> [Entity<gpui_kit::component::input::InputState>; 9] {
        let i = &self.inputs;
        [
            &i.host_name,
            &i.address,
            &i.port,
            &i.user,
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
        self.advanced = false;
        self.keep_form = false;
        self.port_hint(window, cx);
    }

    /// El puerto del protocolo, a la vista sin fijarlo: vacío hereda el del grupo.
    pub(super) fn port_hint(&self, window: &mut Window, cx: &mut Context<Self>) {
        let port = self.protocol.default_port().to_string();
        self.inputs
            .port
            .update(cx, |input, cx| input.set_placeholder(port, window, cx));
    }

    pub(super) fn edit_host(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_host_form(window, cx);
        self.open_group = None;
        let Some(data) = self.current_vault().map(|v| &v.data) else {
            return;
        };
        let Some(profile) = data.profile(id) else {
            return;
        };
        let name_of = |jump: Option<Id>| jump.and_then(|j| data.profile(j)).map(|p| p.name.clone());
        let values = [
            profile.name.clone(),
            if profile.protocol.is_url() {
                url_of(profile)
            } else {
                profile.host.clone()
            },
            profile.port.map(|p| p.to_string()).unwrap_or_default(),
            if profile.protocol.is_url() {
                String::new()
            } else {
                profile.user.clone().unwrap_or_default()
            },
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
        // Abierto si hay algo dentro que se esté usando.
        let advanced = persistent
            || profile.jump.is_some()
            || profile.key_file.is_some()
            || profile.identity.is_some();
        (self.protocol, self.host_env) = (profile.protocol, profile.env);
        self.host_persistent = persistent;
        self.editing = Some(id);
        self.advanced = advanced;
        self.port_hint(window, cx);
        for (input, value) in self.host_fields().iter().zip(values) {
            self.set(input, &value, window, cx);
        }
        self.panel = Panel::AddHost;
        cx.notify();
    }

    fn draft(&mut self, cx: &mut Context<Self>) -> Option<Draft> {
        let [
            name,
            address,
            port,
            user,
            password,
            key_file,
            jump,
            group,
            identity,
        ] = self.host_fields().map(|input| Self::value(&input, cx));
        let (name, address, jump) = (name.trim(), address.trim(), jump.trim());
        let (key_file, group, identity) = (key_file.trim(), group.trim(), identity.trim());
        let (protocol, editing) = (self.protocol, self.editing);
        let ssh = protocol == Protocol::Ssh;
        // Por dónde se puede saltar: FTP, WebDAV y Web no van por túnel.
        let tunnels = matches!(
            protocol,
            Protocol::Ssh | Protocol::Database | Protocol::Vnc | Protocol::Rdp
        );
        let joined;
        let address = if protocol.is_url() {
            address
        } else {
            joined = join_address(user.trim(), address, port.trim());
            &joined
        };
        let data = &self.current_vault()?.data;
        let new_group = group.to_string();
        let group = data.group_named(group).map(|g| g.id);
        let identity = match data.identities.iter().find(|i| i.name == identity) {
            Some(found) => Some(found.id),
            None if identity.is_empty() => None,
            None => {
                self.fail(format!("No hay una identidad llamada «{identity}»"), cx);
                return None;
            }
        };
        let jump = match data
            .profiles
            .iter()
            .find(|p| p.name == jump && p.protocol == Protocol::Ssh && Some(p.id) != editing)
        {
            Some(found) if tunnels => Some(found.id),
            None if tunnels && !jump.is_empty() => {
                {
                    self.fail(format!("No hay otro host SSH llamado «{jump}»"), cx);
                    return None;
                };
            }
            _ => None,
        };
        let parsed = match parse_for(protocol, address, group.is_some() || identity.is_some()) {
            Ok(parsed) => parsed,
            Err(help) => {
                self.fail(help, cx);
                return None;
            }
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
        Some(Draft {
            editing,
            profile,
            password,
            new_group,
        })
    }

    pub(super) fn save_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.draft(cx) else {
            return;
        };
        self.edit(|data| draft.apply(data));
        self.reset_host_form(window, cx);
        self.panel = Panel::Hosts;
        cx.notify();
    }

    /// Conecta con lo escrito; se guarda solo si la conexión funciona.
    pub(super) fn connect_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.draft(cx) else {
            return;
        };
        // Si falla, «Nuevo host» vuelve a mostrar lo escrito.
        self.keep_form = true;
        self.connect_draft(draft, window, cx);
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
            let existing = data.group_named(&name).map(|g| g.id);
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

#[cfg(test)]
mod tests {
    // Sin glob: el `test` de gpui taparía al de Rust.
    use super::{Draft, join_address};
    use pudu_core::model::{Data, Profile};

    #[test]
    fn joins_separate_fields() {
        assert_eq!(join_address("root", "web", "2222"), "root@web:2222");
        assert_eq!(join_address("root", "web:2222", ""), "root@web:2222");
        assert_eq!(join_address("root", "fe80::1", ""), "root@[fe80::1]");
        assert_eq!(
            join_address("ana", "ftp://files", "21"),
            "ftp://ana@files:21"
        );
        assert_eq!(join_address("", "root@web", ""), "root@web");
    }

    #[test]
    fn draft_saves_once_and_edits_in_place() {
        let mut data = Data::default();
        let mut draft = Draft {
            editing: None,
            profile: Profile::default(),
            password: "a".into(),
            new_group: "Nuevo".into(),
        };
        let id = draft.apply(&mut data);
        draft.editing = Some(id);
        draft.profile = data.profile(id).cloned().unwrap_or_default();
        draft.password = "b".into();
        assert_eq!(draft.apply(&mut data), id);
        assert_eq!((data.profiles.len(), data.secrets.len()), (1, 1));
        assert_eq!(data.groups.len(), 1);
    }
}
