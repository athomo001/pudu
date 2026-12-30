//! Ventana principal: vaults, hosts y pestañas.

mod hosts;
mod session;
mod settings;
mod tools;
mod tunnels;
mod update;
mod views;
mod workspace;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::*;
use pudu_core::files::{self, Server, Store};
use pudu_core::import::{self, Preview};
use pudu_core::model::{Data, Env, Id, Protocol, Secret, Target, parse_quick};
use pudu_core::net;
use pudu_core::sponsor::Sponsor;
use pudu_core::vault::{self, Unlock, Vault, VaultError};

use crate::brand::{self, Appearance};
use crate::database::DatabaseView;
use crate::live::{Kind, Live, Source, SudoMemory};
use crate::remote_desktop::{DesktopView, Destination};
use crate::terminal::{Connected, TerminalView, TrustHost};
use crate::transfer::{Connect, Host, OpenHost, TransferView};

struct Slot {
    path: PathBuf,
    password: bool,
    open: Option<Vault>,
}

struct Tab {
    vault: PathBuf,
    view: AnyView,
    title: SharedString,
    focus: FocusHandle,
    icon: IconName,
    /// Solo las pestañas de terminal tienen herramientas de sesión.
    terminal: Option<Entity<TerminalView>>,
    /// `None` en la terminal local.
    route: Option<Arc<Vec<Target>>>,
    profile: Option<Id>,
    /// Host del formulario que se guardará al conectar.
    draft: Option<hosts::Draft>,
    env: Env,
    opened: Instant,
    /// Reenvíos de puertos abiertos en esta sesión; se cierran con la pestaña.
    forwards: Vec<(String, net::Listener)>,
    stats: session::Stats,
    _trust: Option<Subscription>,
}

impl Tab {
    fn id(&self) -> EntityId {
        self.view.entity_id()
    }
}

enum Panel {
    Hosts,
    NewVault,
    AddHost,
    Manage,
    Themes,
    Sponsor,
    Tunnels,
    Settings,
    Import(Preview),
    Terminal(EntityId),
}

struct Inputs {
    password: Entity<InputState>,
    repeat: Entity<InputState>,
    name: Entity<InputState>,
    idle: Entity<InputState>,
    quick: Entity<InputState>,
    quick_password: Entity<InputState>,
    host_name: Entity<InputState>,
    address: Entity<InputState>,
    port: Entity<InputState>,
    user: Entity<InputState>,
    host_password: Entity<InputState>,
    key_file: Entity<InputState>,
    jump: Entity<InputState>,
    snippet_name: Entity<InputState>,
    snippet_command: Entity<InputState>,
    group: Entity<InputState>,
    identity: Entity<InputState>,
    identity_name: Entity<InputState>,
    identity_user: Entity<InputState>,
    identity_password: Entity<InputState>,
    group_name: Entity<InputState>,
    group_user: Entity<InputState>,
    group_port: Entity<InputState>,
    group_identity: Entity<InputState>,
    group_jump: Entity<InputState>,
    search: Entity<InputState>,
    sudo: Entity<InputState>,
    token: Entity<InputState>,
    local_port: Entity<InputState>,
    destination: Entity<InputState>,
    tunnel_name: Entity<InputState>,
    tunnel_host: Entity<InputState>,
    tunnel_port: Entity<InputState>,
    tunnel_destination: Entity<InputState>,
    notes: Entity<TextareaState>,
}

pub struct Pudu {
    dir: Option<PathBuf>,
    vaults: Vec<Slot>,
    current: usize,
    tabs: Vec<Tab>,
    tab_scroll: ScrollHandle,
    /// Puntero y desplazamiento al pulsar sobre las pestañas.
    tab_grab: (Pixels, Pixels),
    /// El último clic fue un arrastre: no elige ni cierra pestañas.
    tab_dragged: bool,
    panel: Panel,
    inputs: Inputs,
    message: Option<String>,
    deleting: Option<Id>,
    busy: bool,
    idle_minutes: u64,
    tool: Option<tools::Tool>,
    live: Option<(EntityId, Kind, Entity<Live>)>,
    _live_events: Option<Subscription>,
    notes_for: Option<Id>,
    protocol: Protocol,
    picking_protocol: bool,
    editing: Option<Id>,
    host_env: Env,
    host_persistent: bool,
    /// Acordeón «Avanzado» del formulario de host.
    advanced: bool,
    /// El formulario tiene datos de una conexión que aún no se guardó.
    keep_form: bool,
    group_env: Env,
    /// Hosts en secciones por grupo en vez de carpetas.
    flat_hosts: bool,
    /// Carpeta abierta: nombre del grupo en minúsculas.
    open_group: Option<String>,
    /// Host recién soltado en un grupo, mientras dura su animación.
    landed: Option<(Id, u64)>,
    drops: u64,
    tunnels: tunnels::Tunnels,
    /// Ausente si no hay carpeta de datos donde recordar el estado.
    sponsor: Option<Sponsor>,
    last_activity: Instant,
    _idle: Task<()>,
    /// Reenviar solos los puertos que escucha el host.
    auto_ports: bool,
    workspace: workspace::Workspace,
    settings: settings::Settings,
    update: update::Update,
    _appearance: Subscription,
    _session: [Task<()>; 2],
    _enter: Vec<Subscription>,
}

impl Pudu {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut field = |placeholder: &str, masked: bool| {
            let placeholder = SharedString::from(placeholder.to_string());
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .masked(masked)
            })
        };
        let inputs = Inputs {
            password: field("Contraseña maestra", true),
            repeat: field("Repite la contraseña", true),
            name: field("Nombre del vault", false),
            idle: field("Bloquear tras N minutos sin uso (0 = nunca)", false),
            quick: field("Conexión rápida: usuario@host, rdp:// o vnc://", false),
            quick_password: field("Contraseña (vacío: clave ~/.ssh)", true),
            host_name: field("Nombre", false),
            address: field("192.168.1.1", false),
            port: field("22", false),
            user: field("Usuario", false),
            host_password: field("Contraseña (se guarda cifrada)", true),
            key_file: field("o ruta de clave privada, p. ej. ~/.ssh/id_ed25519", false),
            jump: field("Saltar por (nombre de otro host, opcional)", false),
            snippet_name: field("Nombre del snippet", false),
            snippet_command: field("Comando", false),
            group: field("Grupo (opcional)", false),
            identity: field("Identidad (opcional)", false),
            identity_name: field("Nombre de la identidad", false),
            identity_user: field("Usuario", false),
            identity_password: field("Contraseña (vacío: no cambiar)", true),
            group_name: field("Nombre del grupo", false),
            group_user: field("Usuario heredado (opcional)", false),
            group_port: field("Puerto heredado (opcional)", false),
            group_identity: field("Identidad heredada (opcional)", false),
            group_jump: field("Saltar por (nombre de un host, opcional)", false),
            search: field("Buscar por nombre, dirección, usuario o grupo", false),
            sudo: field("Contraseña de sudo (vacío: la del host)", true),
            token: field("Token de desbloqueo (PUD1.…)", false),
            local_port: field("Puerto local (vacío: automático)", false),
            destination: field("Destino visto desde el host, p. ej. localhost:5432", false),
            tunnel_name: field("Nombre del túnel", false),
            tunnel_host: field("Host SSH por el que pasa (nombre)", false),
            tunnel_port: field("Puerto que escucha (vacío: automático)", false),
            tunnel_destination: field("Destino, p. ej. localhost:5432", false),
            notes: cx.new(|cx| TextareaState::new(window, cx).rows(12)),
        };

        let enter = [&inputs.password, &inputs.quick, &inputs.quick_password]
            .map(|input| {
                cx.subscribe_in(input, window, |this, input, event, window, cx| {
                    if !matches!(event, InputEvent::PressEnter { .. }) {
                        return;
                    }
                    if *input == this.inputs.password {
                        if this.vaults.iter().any(|v| v.open.is_none())
                            && this.current_vault().is_none()
                        {
                            this.unlock(window, cx);
                        }
                    } else {
                        this.quick_connect(window, cx);
                    }
                })
            })
            .into();

        // La lista se filtra mientras se escribe.
        let mut enter: Vec<Subscription> = enter;
        enter.push(
            cx.subscribe(&inputs.search, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        );

        let idle = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(15))
                    .await;
                let updated = this.update_in(cx, |this, window, cx| {
                    cx.notify();
                    let limit = Duration::from_secs(this.idle_minutes * 60);
                    if this.idle_minutes > 0 && this.last_activity.elapsed() >= limit {
                        this.lock(window, cx);
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        });

        let mut app = Pudu {
            dir: std::env::var_os("PUDU_DATA_DIR")
                .map(PathBuf::from)
                .or_else(|| {
                    directories::ProjectDirs::from("cl", "netics", "pudu")
                        .map(|d| d.data_dir().to_path_buf())
                }),
            vaults: Vec::new(),
            current: 0,
            tabs: Vec::new(),
            tab_scroll: ScrollHandle::new(),
            tab_grab: Default::default(),
            tab_dragged: false,
            panel: Panel::Hosts,
            inputs,
            message: None,
            deleting: None,
            busy: false,
            idle_minutes: 0,
            tool: None,
            live: None,
            _live_events: None,
            notes_for: None,
            protocol: Protocol::Ssh,
            picking_protocol: false,
            editing: None,
            host_env: Env::None,
            host_persistent: false,
            advanced: false,
            keep_form: false,
            group_env: Env::None,
            flat_hosts: false,
            open_group: None,
            landed: None,
            drops: 0,
            tunnels: Default::default(),
            sponsor: None,
            last_activity: Instant::now(),
            _idle: idle,
            auto_ports: true,
            workspace: Default::default(),
            settings: Default::default(),
            update: Default::default(),
            _appearance: cx.observe_window_appearance(window, |_, window, cx| {
                let appearance = *cx.global::<Appearance>();
                if appearance.system {
                    brand::apply_theme(appearance, window, cx);
                }
            }),
            _session: Self::watch_session(cx),
            _enter: enter,
        };
        app.auto_ports = app
            .dir
            .as_ref()
            .is_none_or(|d| !d.join("auto-ports-off").exists());
        app.flat_hosts = app
            .dir
            .as_ref()
            .is_some_and(|d| d.join("flat-hosts").exists());
        app.sponsor = app.dir.as_ref().and_then(|d| Sponsor::load(d).ok());
        let appearance = app.load_appearance();
        brand::apply_theme(appearance, window, cx);
        if let Err(error) = app.load() {
            app.message = Some(error);
        }
        if app.vaults.is_empty() {
            app.panel = Panel::NewVault;
            app.set(&app.inputs.name.clone(), "Personal", window, cx);
        }
        app.start_splash(cx);
        app.restore_workspace(window, cx);
        app.watch_updates(cx);
        app
    }

    /// Oscuro y primer acento si no hay ajuste guardado.
    fn load_appearance(&self) -> Appearance {
        let text = self
            .dir
            .as_ref()
            .and_then(|d| std::fs::read_to_string(d.join("appearance")).ok());
        let mut fields = text.as_deref().unwrap_or_default().split_whitespace();
        let mode = fields.next();
        Appearance {
            dark: mode != Some("light"),
            system: mode == Some("system"),
            dim: mode == Some("dim"),
            accent: fields.next().and_then(|v| v.parse().ok()).unwrap_or(0),
        }
    }

    fn set_appearance(
        &mut self,
        appearance: Appearance,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        brand::apply_theme(appearance, window, cx);
        let mode = match (appearance.system, appearance.dark) {
            (true, _) => "system",
            _ if appearance.dim => "dim",
            (false, true) => "dark",
            (false, false) => "light",
        };
        if let Some(dir) = &self.dir
            && let Err(e) = std::fs::write(
                dir.join("appearance"),
                format!("{mode} {}", appearance.accent),
            )
        {
            self.message = Some(format!("No se guardó el tema: {e}"));
        }
        cx.notify();
    }

    fn value_area(input: &Entity<TextareaState>, cx: &App) -> String {
        input.read(cx).value().to_string()
    }

    /// Lee ajustes y abre los vaults sin contraseña.
    fn load(&mut self) -> Result<(), String> {
        let dir = self
            .dir
            .clone()
            .ok_or("No se encontró la carpeta de datos del usuario")?;
        std::fs::create_dir_all(dir.join("vaults")).map_err(|e| e.to_string())?;
        match std::fs::read_to_string(dir.join("idle-minutes")) {
            Ok(text) => {
                self.idle_minutes = text
                    .trim()
                    .parse()
                    .map_err(|_| "Ajuste de bloqueo dañado")?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
        let mut paths = settings::vault_files(&dir.join("vaults")).map_err(|e| e.to_string())?;
        let mut errors = Vec::new();
        if let Err(e) = settings::back_up(&dir, &paths) {
            errors.push(format!("Respaldo automático: {e}"));
        }
        if let Some(folder) = settings::sync_folder(&dir) {
            match settings::vault_files(&folder) {
                Ok(found) => paths.extend(found),
                Err(e) => errors.push(format!("{}: {e}", folder.display())),
            }
        }
        for path in paths {
            let opened = vault::needs_password(&path).and_then(|password| {
                let open = if password {
                    None
                } else {
                    Some(Vault::open(
                        path.clone(),
                        Unlock::OsKey(&*vault::os_key()?),
                    )?)
                };
                Ok(Slot {
                    path: path.clone(),
                    password,
                    open,
                })
            });
            match opened {
                Ok(slot) => self.vaults.push(slot),
                Err(e) => errors.push(format!("{}: {e}", path.display())),
            }
        }
        self.current = self
            .vaults
            .iter()
            .position(|v| v.open.is_some())
            .unwrap_or(0);
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("\n"))
        }
    }

    fn set(&self, input: &Entity<InputState>, value: &str, window: &mut Window, cx: &mut App) {
        let value = value.to_string();
        input.update(cx, |input, cx| input.set_value(value, window, cx));
    }

    fn value(input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().to_string()
    }

    fn current_vault(&self) -> Option<&Vault> {
        self.vaults
            .get(self.current)
            .and_then(|slot| slot.open.as_ref())
    }

    /// Modifica el vault activo y lo guarda; si no se puede guardar, se informa.
    fn edit<R>(&mut self, change: impl FnOnce(&mut Data) -> R) -> Option<R> {
        let slot = self.vaults.get_mut(self.current)?;
        let vault = slot.open.as_mut()?;
        // Primero lo que haya escrito otro equipo, para no pisarlo.
        if let Err(error) = vault.refresh() {
            self.message = Some(format!("No se pudo releer el vault: {error}"));
            return None;
        }
        let result = change(&mut vault.data);
        if let Err(error) = vault.save() {
            self.message = Some(format!("No se pudo guardar el vault: {error}"));
        }
        // Borrar un host o una regla apaga su túnel.
        self.tunnels.keep(&slot.path, &vault.data.tunnels);
        Some(result)
    }

    fn create_vault(&mut self, with_password: bool, window: &mut Window, cx: &mut Context<Self>) {
        let name = Self::value(&self.inputs.name, cx).trim().to_string();
        let password = Self::value(&self.inputs.password, cx);
        let repeat = Self::value(&self.inputs.repeat, cx);
        let idle = Self::value(&self.inputs.idle, cx);
        let idle: Option<u64> = match idle.trim() {
            "" => None,
            text => match text.parse() {
                Ok(minutes) => Some(minutes),
                Err(_) => return self.fail("Los minutos deben ser un número", cx),
            },
        };
        if name.is_empty() {
            return self.fail("Ponle un nombre al vault", cx);
        }
        if with_password && (password.chars().count() < 8 || password != repeat) {
            return self.fail(
                "La contraseña debe tener 8 caracteres o más y coincidir",
                cx,
            );
        }
        let Some(dir) = self.dir.clone() else { return };
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let path = dir
            .join("vaults")
            .join(format!("{:032x}.pudu", stamp.as_nanos()));
        self.busy = true;
        // Argon2 es lento a propósito: fuera del hilo de la interfaz.
        let task = cx.background_spawn({
            let path = path.clone();
            async move {
                let mut data = Data::default();
                data.name = name;
                if with_password {
                    Vault::create(path, Unlock::Password(&password), data)
                } else {
                    Vault::create(path, Unlock::OsKey(&*vault::os_key()?), data)
                }
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let created = task.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match created {
                    Ok(vault) => {
                        this.vaults.push(Slot {
                            path,
                            password: with_password,
                            open: Some(vault),
                        });
                        this.current = this.vaults.len() - 1;
                        this.panel = Panel::Hosts;
                        this.message = None;
                        if let Some(minutes) = idle {
                            this.idle_minutes = minutes;
                            if let Err(e) =
                                std::fs::write(dir.join("idle-minutes"), minutes.to_string())
                            {
                                this.message =
                                    Some(format!("No se guardó el ajuste de bloqueo: {e}"));
                            }
                        }
                        this.clear_secrets(window, cx);
                    }
                    Err(error) => this.message = Some(error.to_string()),
                }
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
        cx.notify();
    }

    fn unlock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let password = Self::value(&self.inputs.password, cx);
        if self.busy || password.is_empty() {
            return;
        }
        let paths: Vec<PathBuf> = self
            .vaults
            .iter()
            .filter(|v| v.open.is_none())
            .map(|v| v.path.clone())
            .collect();
        self.busy = true;
        let task = cx.background_spawn(async move {
            paths
                .into_iter()
                .map(|path| (path.clone(), Vault::open(path, Unlock::Password(&password))))
                .collect::<Vec<_>>()
        });
        cx.spawn_in(window, async move |this, cx| {
            let results = task.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.last_activity = Instant::now();
                let mut opened = None;
                let mut failure = None;
                for (path, result) in results {
                    let Some(index) = this.vaults.iter().position(|v| v.path == path) else {
                        continue;
                    };
                    match result {
                        Ok(vault) => {
                            this.vaults[index].open = Some(vault);
                            opened.get_or_insert(index);
                        }
                        // Puede tener contraseña propia.
                        Err(VaultError::WrongKey) => {}
                        Err(error) => failure = Some(error.to_string()),
                    }
                }
                this.message = failure;
                match opened {
                    Some(index) => {
                        this.current = index;
                        this.panel = Panel::Hosts;
                    }
                    None => {
                        this.message
                            .get_or_insert_with(|| "Contraseña incorrecta o vault dañado".into());
                    }
                }
                this.clear_secrets(window, cx);
                this.restore_workspace(window, cx);
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
        cx.notify();
    }

    /// Cierra los vaults con contraseña y sus conexiones.
    fn lock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for slot in self.vaults.iter_mut().filter(|v| v.password) {
            slot.open = None;
            self.tabs.retain(|tab| tab.vault != slot.path);
            self.tunnels.keep(&slot.path, &[]);
            self.workspace.locked(&slot.path);
        }
        self.panel = Panel::Hosts;
        self.deleting = None;
        cx.set_global(SudoMemory::default());
        self.clear_secrets(window, cx);
        // El panel retiene la sesión SSH y el editor, notas descifradas.
        self.live = None;
        self._live_events = None;
        self.load_notes(window, cx);
        self.reset_host_form(window, cx);
        for input in [
            &self.inputs.snippet_name,
            &self.inputs.snippet_command,
            &self.inputs.local_port,
            &self.inputs.destination,
            &self.inputs.tunnel_name,
            &self.inputs.tunnel_host,
            &self.inputs.tunnel_port,
            &self.inputs.tunnel_destination,
        ] {
            self.set(input, "", window, cx);
        }
        if self.current_vault().is_none() {
            self.current = self
                .vaults
                .iter()
                .position(|v| v.open.is_some())
                .unwrap_or(self.current);
        }
        cx.notify();
    }

    fn clear_secrets(&self, window: &mut Window, cx: &mut App) {
        let i = &self.inputs;
        for input in [
            &i.password,
            &i.repeat,
            &i.quick_password,
            &i.host_password,
            &i.identity_password,
            &i.sudo,
        ] {
            self.set(input, "", window, cx);
        }
    }

    fn unlock_sponsor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let token = Self::value(&self.inputs.token, cx);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let (Some(sponsor), Some(dir)) = (&mut self.sponsor, &self.dir) else {
            return;
        };
        match sponsor.unlock(dir, &token, now) {
            Ok(()) => {
                self.panel = Panel::Hosts;
                self.message = None;
                self.set(&self.inputs.token.clone(), "", window, cx);
                cx.notify();
            }
            Err(error) => self.fail(error, cx),
        }
    }

    fn fail(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.message = Some(message.into());
        cx.notify();
    }

    fn open_terminal(
        &mut self,
        route: Option<(SharedString, Arc<Vec<Target>>)>,
        profile: Option<Id>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault) = self.current_vault() else {
            return;
        };
        let known: Vec<_> = vault.data.known_hosts.clone().into_iter().collect();
        let (view, route, icon, trust) = match route {
            None => (cx.new(TerminalView::local), None, IconName::Terminal, None),
            Some((title, route)) => {
                let tmux = self.tmux_name(profile);
                let view = cx.new(|cx| TerminalView::ssh(title, route.clone(), known, tmux, cx));
                let trust = cx.subscribe_in(&view, window, Self::trust);
                let ok = cx.subscribe_in(&view, window, Self::connected);
                let events = Subscription::join(trust, ok);
                (view, Some(route), IconName::Server, Some(events))
            }
        };
        let tab = Tab {
            vault: PathBuf::new(),
            title: view.read(cx).title.clone(),
            focus: view.focus_handle(cx),
            view: view.clone().into(),
            icon,
            terminal: Some(view),
            route,
            profile,
            draft: None,
            env: Env::None,
            opened: Instant::now(),
            forwards: Vec::new(),
            stats: Default::default(),
            _trust: trust,
        };
        self.push_tab(tab, window, cx);
    }

    fn push_tab(&mut self, mut tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        let Some(vault) = self.current_vault() else {
            return;
        };
        tab.env = tab
            .profile
            .and_then(|id| vault.data.profile(id))
            .map_or(Env::None, |p| vault.data.env_of(p));
        tab.vault = self.vaults[self.current].path.clone();
        window.focus(&tab.focus, cx);
        self.panel = Panel::Terminal(tab.id());
        self.message = None;
        self.tabs.push(tab);
        // Que la pestaña nueva quede a la vista.
        let path = &self.vaults[self.current].path;
        let shown = self.tabs.iter().filter(|t| &t.vault == path).count();
        self.tab_scroll.scroll_to_item(shown - 1);
        self.load_notes(window, cx);
        cx.notify();
    }

    /// Pestaña de archivos, base de datos o escritorio remoto.
    fn open_view<V: Render + Focusable + EventEmitter<TrustHost> + EventEmitter<Connected>>(
        &mut self,
        view: Entity<V>,
        title: SharedString,
        icon: IconName,
        profile: Option<Id>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trust = cx.subscribe_in(&view, window, Self::trust);
        let ok = cx.subscribe_in(&view, window, Self::connected);
        let tab = Tab {
            vault: PathBuf::new(),
            title,
            focus: view.focus_handle(cx),
            view: view.into(),
            icon,
            terminal: None,
            route: None,
            profile,
            draft: None,
            env: Env::None,
            opened: Instant::now(),
            forwards: Vec::new(),
            stats: Default::default(),
            _trust: Some(Subscription::join(trust, ok)),
        };
        self.push_tab(tab, window, cx);
    }

    /// Guarda la huella aceptada en el vault de la pestaña y reconecta.
    fn trust<V: 'static>(
        &mut self,
        view: &Entity<V>,
        event: &TrustHost,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.tabs.iter().position(|t| t.id() == view.entity_id()) else {
            return;
        };
        let tab = self.tabs.remove(index);
        self.edit(|data| {
            if event.key.is_empty() {
                data.known_hosts.remove(&event.host);
            } else {
                data.known_hosts
                    .insert(event.host.clone(), event.key.clone());
            }
        });
        if let Some(draft) = tab.draft {
            return self.connect_draft(draft, window, cx);
        }
        match (tab.profile, tab.route) {
            (Some(id), _) => self.connect(id, window, cx),
            // Conexión rápida: no hay perfil del que volver a partir.
            (None, Some(route)) => self.open_terminal(Some((tab.title, route)), None, window, cx),
            (None, None) => {
                self.panel = Panel::Hosts;
                self.message = Some("Huella actualizada: vuelve a conectar".into());
                cx.notify();
            }
        }
    }

    /// La pestaña conectó: si venía del formulario, ahora sí se guarda el host.
    fn connected<V: 'static>(
        &mut self,
        view: &Entity<V>,
        _: &Connected,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.tabs.iter().position(|t| t.id() == view.entity_id()) else {
            return;
        };
        // Tras reconectar, los puertos de la sesión anterior ya no sirven.
        if self.tabs[index].terminal.is_some() {
            self.tabs[index].forwards.clear();
            self.tabs[index].stats = Default::default();
        }
        let Some(draft) = self.tabs[index].draft.take() else {
            return;
        };
        let path = &self.tabs[index].vault;
        let Some(vault) = self.vaults.iter().position(|v| &v.path == path) else {
            return;
        };
        // `edit` actúa sobre el vault activo, que puede haber cambiado.
        let current = std::mem::replace(&mut self.current, vault);
        self.tabs[index].profile = self.edit(|data| draft.apply(data));
        self.current = current;
        self.reset_host_form(window, cx);
        cx.notify();
    }

    fn connect_draft(&mut self, draft: hosts::Draft, window: &mut Window, cx: &mut Context<Self>) {
        let Some(vault) = self.current_vault() else {
            return;
        };
        let mut data = vault.data.clone();
        let id = draft.apply(&mut data);
        // Una web se abre fuera: no hay forma de saber si respondió.
        if draft.is_web() {
            self.edit(|data| draft.apply(data));
            self.reset_host_form(window, cx);
            self.panel = Panel::Hosts;
            if let Some(url) = data.profile(id).map(|p| p.host.clone()) {
                cx.open_url(&url);
            }
            return cx.notify();
        }
        let tabs = self.tabs.len();
        self.open_host(&data, id, None, window, cx);
        if self.tabs.len() > tabs
            && let Some(tab) = self.tabs.last_mut()
        {
            tab.env = data.profile(id).map_or(Env::None, |p| data.env_of(p));
            tab.draft = Some(draft);
        }
    }

    fn connect(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        self.open_group = None;
        let Some(vault) = self.current_vault() else {
            return;
        };
        let data = vault.data.clone();
        self.open_host(&data, id, Some(id), window, cx);
    }

    /// Abre la pestaña del host `id` de `data`; `saved` es su id si ya está en el vault.
    fn open_host(
        &mut self,
        data: &Data,
        id: Id,
        saved: Option<Id>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(profile) = data.profile(id) else {
            return;
        };
        let protocol = profile.protocol;
        let address = profile.host.clone();
        // Se revalida al abrir: el vault pudo venir de otro equipo.
        if protocol == Protocol::Web {
            return match is_web_url(&address) {
                true => cx.open_url(&address),
                false => self.fail("La URL del host no es http:// ni https://", cx),
            };
        }
        let title = SharedString::from(profile.name.clone());
        let route = match data.route(id) {
            Ok(route) => route,
            Err(error) => return self.fail(error.to_string(), cx),
        };
        let known = data.known_hosts.clone();
        let Some(target) = route.last() else { return };
        let password = password_of(target);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        match protocol {
            Protocol::Ssh => self.open_terminal(Some((title, Arc::new(route))), saved, window, cx),
            Protocol::Web => {}
            Protocol::Ftp | Protocol::WebDav => {
                let store = file_server(protocol, address.clone(), target, &known);
                let sudo = self.inputs.sudo.clone();
                let view = cx.new(|cx| {
                    Live::new(
                        Kind::Files,
                        Source::Store(store),
                        sudo,
                        None,
                        String::new(),
                        cx,
                    )
                });
                let title = if protocol == Protocol::Ftp && files::is_plain_ftp(&address) {
                    format!("{title} · sin cifrar").into()
                } else {
                    title
                };
                self.open_view(view, title, IconName::Folder, saved, window, cx);
            }
            Protocol::Database => {
                let view =
                    cx.new(|cx| DatabaseView::new(address, route, password, known, window, cx));
                self.open_view(view, title, IconName::Database, saved, window, cx);
            }
            Protocol::Vnc | Protocol::Rdp => {
                let to = Destination {
                    protocol,
                    route: Arc::new(route),
                    password,
                    known,
                    size_file: self.dir.as_ref().map(|d| d.join("rdp-size")),
                };
                let view = cx.new(|cx| DesktopView::new(to, cx));
                self.open_view(view, title, IconName::Monitor, saved, window, cx);
            }
        }
        self.edit(|data| {
            if let Some(profile) = data.profiles.iter_mut().find(|p| p.id == id) {
                profile.last_used = now;
            }
        });
    }

    /// Pestaña de archivos en dos paneles.
    fn open_transfer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(vault) = self.current_vault() else {
            return;
        };
        let path = self.vaults[self.current].path.clone();
        let hosts = vault
            .data
            .profiles
            .iter()
            .filter(|p| matches!(p.protocol, Protocol::Ssh | Protocol::Ftp | Protocol::WebDav))
            .map(|p| Host {
                id: p.id,
                name: p.name.clone().into(),
                detail: p.host.clone().into(),
                protocol: p.protocol,
            })
            .collect();
        let view = cx.new(|cx| TransferView::new(hosts, window, cx));
        let trust = cx.subscribe(&view, |this, view, event: &TrustHost, cx| {
            this.edit(|data| {
                data.known_hosts
                    .insert(event.host.clone(), event.key.clone())
            });
            view.update(cx, |view, cx| view.retry(&event.host, cx));
        });
        let open = cx.subscribe_in(
            &view,
            window,
            move |this, view, event: &OpenHost, window, cx| {
                let to = this.connection(&path, event.id);
                view.update(cx, |view, cx| view.connect(event.side, to, window, cx));
            },
        );
        let tab = Tab {
            vault: PathBuf::new(),
            title: "Archivos".into(),
            focus: view.focus_handle(cx),
            view: view.into(),
            icon: IconName::FolderOpen,
            terminal: None,
            route: None,
            profile: None,
            draft: None,
            env: Env::None,
            opened: Instant::now(),
            forwards: Vec::new(),
            stats: Default::default(),
            _trust: Some(Subscription::join(trust, open)),
        };
        self.push_tab(tab, window, cx);
    }

    /// Credenciales y ruta de un host del vault `path`, para un panel de archivos.
    fn connection(&self, path: &std::path::Path, id: Id) -> Result<Connect, String> {
        let data = &self
            .vaults
            .iter()
            .find(|v| v.path == path)
            .and_then(|v| v.open.as_ref())
            .ok_or("El vault está bloqueado")?
            .data;
        let profile = data.profile(id).ok_or("El host ya no existe")?;
        let route = data.route(id).map_err(|e| e.to_string())?;
        let target = route.last().ok_or("El host no tiene dirección")?;
        let known = data.known_hosts.clone();
        Ok(match profile.protocol {
            Protocol::Ssh => Connect::Ssh {
                password: password_of(target),
                route,
                known,
            },
            protocol => Connect::Store(file_server(protocol, profile.host.clone(), target, &known)),
        })
    }

    fn quick_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = Self::value(&self.inputs.quick, cx);
        let text = text.trim();
        let desktop = [("rdp://", Protocol::Rdp), ("vnc://", Protocol::Vnc)]
            .into_iter()
            .find_map(|(scheme, protocol)| Some((text.strip_prefix(scheme)?, protocol)));
        if let Some((address, protocol)) = desktop {
            return self.quick_desktop(address, protocol, window, cx);
        }
        let Some(profile) = parse_quick(text) else {
            return self.fail(
                "Usa usuario@host:puerto, rdp://usuario@host o vnc://host",
                cx,
            );
        };
        let password = Self::value(&self.inputs.quick_password, cx);
        let key_file = password.is_empty().then(default_key).flatten();
        let target = Target {
            host: profile.host,
            port: profile.port.unwrap_or(22),
            user: profile.user.unwrap_or_default(),
            secret: (!password.is_empty()).then(|| Secret::Password(password)),
            key_file,
        };
        self.set(&self.inputs.quick_password.clone(), "", window, cx);
        self.open_terminal(
            Some((profile.name.into(), Arc::new(vec![target]))),
            None,
            window,
            cx,
        );
    }

    fn quick_desktop(
        &mut self,
        address: &str,
        protocol: Protocol,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(profile) = hosts::parse_address(address, true) else {
            return self.fail("Usa rdp://usuario@host o vnc://host:puerto", cx);
        };
        let Some(vault) = self.current_vault() else {
            return;
        };
        let known = vault.data.known_hosts.clone();
        let port = if protocol == Protocol::Rdp {
            3389
        } else {
            5900
        };
        let title = SharedString::from(profile.host.clone());
        let password = Self::value(&self.inputs.quick_password, cx);
        self.set(&self.inputs.quick_password.clone(), "", window, cx);
        let to = Destination {
            protocol,
            route: Arc::new(vec![Target {
                host: profile.host,
                port: profile.port.unwrap_or(port),
                user: profile.user.unwrap_or_default(),
                secret: None,
                key_file: None,
            }]),
            password,
            known,
            size_file: self.dir.as_ref().map(|d| d.join("rdp-size")),
        };
        let view = cx.new(|cx| DesktopView::new(to, cx));
        self.open_view(view, title, IconName::Monitor, None, window, cx);
    }

    fn preview_import(&mut self, cx: &mut Context<Self>) {
        let Some(home) = directories::BaseDirs::new() else {
            return self.fail("No se encontró la carpeta del usuario", cx);
        };
        let path = home.home_dir().join(".ssh").join("config");
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                self.panel = Panel::Import(import::parse_ssh_config(&text));
                cx.notify();
            }
            Err(e) => self.fail(format!("No se pudo leer {}: {e}", path.display()), cx),
        }
    }

    /// JSON o CSV elegido por el usuario.
    fn import_file(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Importar".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this, cx| match read_import(&path) {
                Ok(preview) => {
                    this.panel = Panel::Import(preview);
                    cx.notify();
                }
                Err(error) => this.fail(error, cx),
            });
        })
        .detach();
    }

    fn apply_import(&mut self, cx: &mut Context<Self>) {
        let Panel::Import(mut preview) = std::mem::replace(&mut self.panel, Panel::Hosts) else {
            return;
        };
        if let Some(added) = self.edit(|data| import::apply(data, &mut preview)) {
            let mut lines = vec![format!("{added} hosts importados")];
            lines.append(&mut preview.warnings);
            self.message.get_or_insert(lines.join("\n"));
        }
        cx.notify();
    }
}

fn password_of(target: &Target) -> String {
    match &target.secret {
        Some(Secret::Password(password)) => password.clone(),
        _ => String::new(),
    }
}

/// Servidor FTP o WebDAV con el certificado que el usuario haya aceptado.
fn file_server(
    protocol: Protocol,
    address: String,
    target: &Target,
    known: &std::collections::BTreeMap<String, String>,
) -> Store {
    let endpoint = if protocol == Protocol::Ftp {
        let host = address.strip_prefix("ftp://").unwrap_or(&address);
        format!("{host}:{}", target.port)
    } else {
        endpoint_of(&address)
    };
    let server = Arc::new(Server {
        port: target.port,
        user: target.user.clone(),
        password: password_of(target),
        pinned: known.get(&format!("tls:{endpoint}")).cloned(),
        address,
    });
    match protocol {
        Protocol::Ftp => Store::Ftp(server),
        _ => Store::WebDav(server),
    }
}

fn read_import(path: &std::path::Path) -> Result<Preview, String> {
    const LIMIT: u64 = 10 * 1024 * 1024;
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > LIMIT {
        return Err("El archivo supera los 10 MB".into());
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    // Excel en Windows suele guardar el CSV en Latin-1 y no en UTF-8.
    let text = String::from_utf8(bytes)
        .unwrap_or_else(|e| e.into_bytes().into_iter().map(char::from).collect());
    import::parse_file(&text)
}

fn default_key() -> Option<String> {
    let home = directories::BaseDirs::new()?;
    ["id_ed25519", "id_ecdsa", "id_rsa"]
        .iter()
        .map(|name| home.home_dir().join(".ssh").join(name))
        .find(|path| path.is_file())
        .map(|path| path.to_string_lossy().into_owned())
}

/// `host:puerto` de una URL, como lo nombra la confirmación de certificado.
fn endpoint_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let has_port = host
        .rsplit_once(':')
        .is_some_and(|(_, p)| p.parse::<u16>().is_ok());
    match (has_port, url.starts_with("http://")) {
        (true, _) => host.to_string(),
        (false, true) => format!("{host}:80"),
        (false, false) => format!("{host}:443"),
    }
}

fn is_web_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    ["http://", "https://"].iter().any(|scheme| {
        lower
            .strip_prefix(scheme)
            .is_some_and(|rest| !rest.is_empty())
    }) && !url.contains(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::{endpoint_of, is_web_url};

    #[test]
    fn certificate_endpoint_of_a_url() {
        assert_eq!(endpoint_of("https://u@nas.local/dav/x"), "nas.local:443");
        assert_eq!(endpoint_of("https://[::1]:8443/"), "[::1]:8443");
        assert_eq!(endpoint_of("http://nas"), "nas:80");
    }

    #[test]
    fn only_http_urls_are_opened() {
        assert!(is_web_url("https://pudu.local:8443/x"));
        for bad in [
            "file:///c:/x",
            "javascript:alert(1)",
            "http://",
            "https://a b",
        ] {
            assert!(!is_web_url(bad), "{bad}");
        }
    }
}
