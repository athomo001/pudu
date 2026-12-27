//! Pestaña de archivos en dos paneles: se copia de un lado al otro (SFTP, SCP, FTP, WebDAV o local).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, Disableable, Icon, Selectable, Sizable};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pudu_core::files::{self, Entry, Existing, Store};
use pudu_core::model::{Id, Protocol, Target};
use pudu_core::ssh::{self, Remote};
use tokio::sync::oneshot;

use crate::live::{bytes, on_session, recall_sudo, remember_sudo, sudo_key};
use crate::terminal::{TrustHost, Unknown, trust_notice, unknown_of};

/// Copias simultáneas; las demás esperan turno.
const PARALLEL: usize = 3;

/// Un host guardado que se puede abrir en un panel.
#[derive(Clone)]
pub struct Host {
    pub id: Id,
    pub name: SharedString,
    pub detail: SharedString,
    pub protocol: Protocol,
}

/// Lo que la aplicación entrega para abrir un host: las credenciales salen del vault.
pub enum Connect {
    Ssh {
        route: Vec<Target>,
        known: BTreeMap<String, String>,
        password: String,
    },
    Store(Store),
}

/// El panel pide abrir un host guardado.
pub struct OpenHost {
    pub side: usize,
    pub id: Id,
}

#[derive(Default)]
struct Pane {
    title: SharedString,
    /// `None` con `store: None`: todavía se está eligiendo.
    host: Option<Id>,
    store: Option<Store>,
    /// Conexión SSH sin elevar: permite cambiar entre SFTP, SCP y administrador.
    remote: Option<Remote>,
    scp: bool,
    saved_password: String,
    sudo_key: String,
    path: String,
    entries: Vec<Entry>,
    selected: BTreeSet<String>,
    busy: bool,
    message: Option<SharedString>,
    unknown: Option<Unknown>,
    prompt: Option<Prompt>,
    /// Descarta respuestas de una conexión que el panel ya dejó.
    generation: u64,
}

/// Fila de confirmación abierta bajo la lista.
enum Prompt {
    NewFolder,
    Rename(String),
    Delete(Vec<Entry>),
    Sudo,
    Mode(String),
    Replace(Batch),
}

/// Copias pedidas a una carpeta, a la espera de decidir qué hacer con las que ya existen.
struct Batch {
    from: Store,
    /// Carpeta de origen y entrada.
    items: Vec<(String, Entry)>,
    into: String,
    /// Nombres que ya están en el destino.
    taken: BTreeSet<String>,
}

struct Inputs {
    filter: Entity<InputState>,
    path: Entity<InputState>,
    name: Entity<InputState>,
    sudo: Entity<InputState>,
}

#[derive(PartialEq)]
enum State {
    Waiting,
    Running,
    Done,
    Failed(SharedString),
}

struct Job {
    id: usize,
    entry: Entry,
    from: Store,
    folder: String,
    to: Store,
    into: String,
    /// Panel que hay que refrescar al terminar.
    side: usize,
    existing: Existing,
    done: Arc<AtomicU64>,
    state: State,
    /// Soltarlo corta la copia en marcha.
    cancel: Option<oneshot::Sender<()>>,
}

/// Lo que se arrastra: el archivo tomado, o toda la selección si forma parte de ella.
#[derive(Clone)]
struct Dragged {
    side: usize,
    name: String,
}

impl Render for Dragged {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(cx.theme().radius)
            .bg(cx.theme().secondary)
            .text_color(cx.theme().foreground)
            .text_sm()
            .child(self.name.clone())
    }
}

pub struct TransferView {
    focus: FocusHandle,
    hosts: Vec<Host>,
    panes: [Pane; 2],
    inputs: [Inputs; 2],
    jobs: VecDeque<Job>,
    next_job: usize,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<TrustHost> for TransferView {}
impl EventEmitter<OpenHost> for TransferView {}

impl Focusable for TransferView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TransferView {
    pub fn new(hosts: Vec<Host>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subscriptions = Vec::new();
        let inputs = [0, 1].map(|side| {
            let mut field = |placeholder: &'static str, masked: bool| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(placeholder)
                        .masked(masked)
                })
            };
            let inputs = Inputs {
                filter: field("Buscar host", false),
                path: field("Ruta", false),
                name: field("Nombre", false),
                sudo: field("Contraseña de sudo (vacío: la del host)", true),
            };
            subscriptions.push(cx.subscribe(&inputs.filter, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }));
            for input in [&inputs.path, &inputs.name, &inputs.sudo] {
                subscriptions.push(cx.subscribe_in(
                    input,
                    window,
                    move |this: &mut Self, input, event, window, cx| {
                        if !matches!(event, InputEvent::PressEnter { .. }) {
                            return;
                        }
                        if *input == this.inputs[side].path {
                            let path = input.read(cx).value().trim().to_string();
                            this.list(side, path, window, cx);
                        } else {
                            this.confirm(side, window, cx);
                        }
                    },
                ));
            }
            inputs
        });
        let mut view = TransferView {
            focus: cx.focus_handle(),
            hosts,
            panes: Default::default(),
            inputs,
            jobs: VecDeque::new(),
            next_job: 0,
            _subscriptions: subscriptions,
        };
        view.open_local(0, window, cx);
        view
    }

    fn reset(&mut self, side: usize, title: SharedString, host: Option<Id>) {
        self.panes[side] = Pane {
            title,
            host,
            generation: self.panes[side].generation + 1,
            ..Pane::default()
        };
    }

    fn open_local(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.reset(side, "Este equipo".into(), None);
        self.panes[side].store = Some(Store::Local);
        self.list(side, ".".into(), window, cx);
    }

    fn choose(&mut self, side: usize, id: Id, cx: &mut Context<Self>) {
        let Some(host) = self.hosts.iter().find(|h| h.id == id) else {
            return;
        };
        self.reset(side, host.name.clone(), Some(id));
        self.panes[side].busy = true;
        cx.emit(OpenHost { side, id });
        cx.notify();
    }

    /// Respuesta de la aplicación a [`OpenHost`].
    pub fn connect(
        &mut self,
        side: usize,
        to: Result<Connect, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match to {
            Err(error) => self.failed(side, error, cx),
            Ok(Connect::Store(store)) => {
                self.panes[side].store = Some(store);
                self.list(side, ".".into(), window, cx);
            }
            Ok(Connect::Ssh {
                route,
                known,
                password,
            }) => {
                self.panes[side].busy = true;
                self.panes[side].saved_password = password;
                self.panes[side].sudo_key = route.last().map(sudo_key).unwrap_or_default();
                let generation = self.panes[side].generation;
                cx.spawn_in(window, async move |this, cx| {
                    let opened = on_session(move || async move {
                        let remote = ssh::open(&route, |host| known.get(host).cloned()).await?;
                        // Sin SFTP (Dropbear, routers) se cae a SCP.
                        let sftp = remote.sftp().await.is_ok();
                        Ok((remote, sftp))
                    })
                    .await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        if this.panes[side].generation != generation {
                            return;
                        }
                        match opened {
                            Ok((remote, sftp)) => {
                                let pane = &mut this.panes[side];
                                pane.scp = !sftp;
                                pane.store = Some(match sftp {
                                    true => Store::Sftp(remote.clone()),
                                    false => Store::Scp(remote.clone()),
                                });
                                pane.remote = Some(remote);
                                if !sftp {
                                    pane.message = Some("El servidor no ofrece SFTP: SCP".into());
                                }
                                this.list(side, ".".into(), window, cx);
                            }
                            Err(error) => match unknown_of(&error) {
                                Some(unknown) => {
                                    this.panes[side].unknown = Some(unknown);
                                    this.panes[side].busy = false;
                                    cx.notify();
                                }
                                None => this.failed(side, error.to_string(), cx),
                            },
                        }
                    });
                })
                .detach();
            }
        }
    }

    /// La huella ya se guardó en el vault: se reintenta en los paneles que la pedían.
    pub fn retry(&mut self, host: &str, cx: &mut Context<Self>) {
        for side in 0..2 {
            let pane = &self.panes[side];
            if let (Some((asked, ..)), Some(id)) = (&pane.unknown, pane.host)
                && asked == host
            {
                self.choose(side, id, cx);
            }
        }
    }

    fn failed(&mut self, side: usize, error: String, cx: &mut Context<Self>) {
        self.panes[side].busy = false;
        self.panes[side].message = Some(error.into());
        cx.notify();
    }

    fn list(&mut self, side: usize, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let pane = &mut self.panes[side];
        let Some(store) = pane.store.clone() else {
            return;
        };
        pane.busy = true;
        pane.unknown = None;
        pane.generation += 1;
        let generation = pane.generation;
        cx.spawn_in(window, async move |this, cx| {
            let listed = on_session(move || async move { store.list(&path).await }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                let pane = &mut this.panes[side];
                if pane.generation != generation {
                    return;
                }
                pane.busy = false;
                match listed {
                    Ok((path, entries)) => {
                        let value = path.clone();
                        this.inputs[side]
                            .path
                            .update(cx, |input, cx| input.set_value(value, window, cx));
                        if pane.path != path {
                            pane.selected.clear();
                        }
                        pane.selected
                            .retain(|name| entries.iter().any(|e| &e.name == name));
                        (pane.path, pane.entries) = (path, entries);
                    }
                    Err(error) => match unknown_of(&error) {
                        Some(unknown) => pane.unknown = Some(unknown),
                        None => pane.message = Some(error.to_string().into()),
                    },
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn refresh(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.panes[side].path.clone();
        let path = if path.is_empty() { ".".into() } else { path };
        self.list(side, path, window, cx);
    }

    fn up(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) {
        let path = files::child(&self.panes[side].path, "..");
        self.list(side, path, window, cx);
    }

    fn click(
        &mut self,
        side: usize,
        index: usize,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = &mut self.panes[side];
        let Some(entry) = pane.entries.get(index) else {
            return;
        };
        let name = entry.name.clone();
        if event.click_count() >= 2 && entry.directory {
            let path = files::child(&pane.path, &name);
            return self.list(side, path, window, cx);
        }
        let modifiers = event.modifiers();
        if modifiers.shift {
            // Rango desde el primer seleccionado hasta la fila pulsada.
            let first = pane
                .entries
                .iter()
                .position(|e| pane.selected.contains(&e.name))
                .unwrap_or(index);
            for entry in &pane.entries[first.min(index)..=first.max(index)] {
                pane.selected.insert(entry.name.clone());
            }
        } else if modifiers.secondary(cx) {
            if !pane.selected.remove(&name) {
                pane.selected.insert(name);
            }
        } else {
            pane.selected = BTreeSet::from([name]);
        }
        cx.notify();
    }

    fn chosen(&self, side: usize) -> Vec<Entry> {
        let pane = &self.panes[side];
        pane.entries
            .iter()
            .filter(|e| pane.selected.contains(&e.name))
            .cloned()
            .collect()
    }

    /// Encola la copia hacia la carpeta abierta en el panel `side`; si algo ya existe, pregunta.
    fn enqueue(
        &mut self,
        from: Store,
        items: Vec<(String, Entry)>,
        side: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = &mut self.panes[side];
        if pane.store.is_none() || pane.path.is_empty() {
            pane.message = Some("Abre primero el destino".into());
            return cx.notify();
        }
        let taken: BTreeSet<String> = items
            .iter()
            .filter(|(_, e)| pane.entries.iter().any(|there| there.name == e.name))
            .map(|(_, e)| e.name.clone())
            .collect();
        let batch = Batch {
            from,
            items,
            into: pane.path.clone(),
            taken,
        };
        if batch.taken.is_empty() {
            self.start(batch, side, true, window, cx);
        } else {
            self.ask(side, Prompt::Replace(batch), window, cx);
        }
    }

    /// `replace`: reemplazar lo que ya existe; si no, se omite.
    fn start(
        &mut self,
        batch: Batch,
        side: usize,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(to) = self.panes[side].store.clone() else {
            return;
        };
        for (folder, entry) in batch.items {
            let existing = match batch.taken.contains(&entry.name) {
                true if !replace => continue,
                true => Existing::Replace,
                false => Existing::Refuse,
            };
            self.next_job += 1;
            self.jobs.push_back(Job {
                id: self.next_job,
                entry,
                from: batch.from.clone(),
                folder,
                to: to.clone(),
                into: batch.into.clone(),
                side,
                existing,
                done: Arc::default(),
                state: State::Waiting,
                cancel: None,
            });
        }
        self.run_next(window, cx);
        cx.notify();
    }

    /// Vuelve a poner en cola una copia que falló; lo que llegó a medias se continúa.
    fn retry_job(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) else {
            return;
        };
        // Lo que hay dentro de una carpeta a medias lo puso esta copia.
        if job.entry.directory && job.existing == Existing::Refuse {
            job.existing = Existing::Skip;
        }
        job.done = Arc::default();
        job.state = State::Waiting;
        self.run_next(window, cx);
        cx.notify();
    }

    fn copy_across(
        &mut self,
        from: usize,
        entries: Vec<Entry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = &self.panes[from];
        let Some(store) = pane.store.clone() else {
            return;
        };
        let folder = pane.path.clone();
        let items = entries.into_iter().map(|e| (folder.clone(), e)).collect();
        self.enqueue(store, items, 1 - from, window, cx);
    }

    fn dropped(
        &mut self,
        side: usize,
        dragged: &Dragged,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if dragged.side == side {
            return;
        }
        let pane = &self.panes[dragged.side];
        let entries = if pane.selected.contains(&dragged.name) {
            self.chosen(dragged.side)
        } else {
            pane.entries
                .iter()
                .filter(|e| e.name == dragged.name)
                .cloned()
                .collect()
        };
        self.copy_across(dragged.side, entries, window, cx);
    }

    /// Archivos soltados desde el explorador del sistema.
    fn dropped_paths(
        &mut self,
        side: usize,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut items = Vec::new();
        for path in paths.paths() {
            let (Some(folder), Some(name), Ok(data)) =
                (path.parent(), path.file_name(), std::fs::metadata(path))
            else {
                continue;
            };
            let entry = Entry {
                name: name.to_string_lossy().into_owned(),
                directory: data.is_dir(),
                size: data.len(),
                ..Entry::default()
            };
            items.push((folder.to_string_lossy().replace('\\', "/"), entry));
        }
        self.enqueue(Store::Local, items, side, window, cx);
    }

    /// Arranca copias en espera hasta llenar los turnos.
    fn run_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while self.run_one(window, cx) {}
    }

    fn run_one(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let running: Vec<_> = self
            .jobs
            .iter()
            .filter(|j| j.state == State::Running)
            .map(|j| (j.side, j.into.clone(), j.entry.name.clone()))
            .collect();
        if running.len() >= PARALLEL {
            return false;
        }
        // Dos copias al mismo archivo escribirían en el mismo parcial.
        let free = |j: &&mut Job| {
            j.state == State::Waiting
                && !running
                    .iter()
                    .any(|(s, i, n)| (*s, i, n) == (j.side, &j.into, &j.entry.name))
        };
        let Some(job) = self.jobs.iter_mut().find(free) else {
            return false;
        };
        job.state = State::Running;
        let (cancel, cancelled) = oneshot::channel();
        job.cancel = Some(cancel);
        let id = job.id;
        let (from, folder, entry) = (job.from.clone(), job.folder.clone(), job.entry.clone());
        let (to, into, done) = (job.to.clone(), job.into.clone(), job.done.clone());
        let existing = job.existing;
        cx.spawn_in(window, async move |this, cx| {
            let result = on_session(move || async move {
                tokio::select! {
                    result = files::copy(&from, &folder, &entry, &to, &into, existing, done) => result,
                    _ = cancelled => Err(ssh::SshError::Command("cancelado".into())),
                }
            })
            .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(job) = this.jobs.iter_mut().find(|j| j.id == id) else {
                    return;
                };
                job.cancel = None;
                job.state = match result {
                    Ok(()) => State::Done,
                    Err(error) => State::Failed(error.to_string().into()),
                };
                let side = job.side;
                this.refresh(side, window, cx);
                this.run_next(window, cx);
            });
        })
        .detach();
        // El contador de bytes avanza fuera de la interfaz: se repinta mientras dura.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let running = this.update(cx, |this, cx| {
                    cx.notify();
                    this.jobs
                        .iter()
                        .any(|j| j.id == id && j.state == State::Running)
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
        true
    }

    fn ask(&mut self, side: usize, prompt: Prompt, window: &mut Window, cx: &mut Context<Self>) {
        let name = match &prompt {
            Prompt::Rename(name) => name.clone(),
            Prompt::Mode(name) => self.panes[side]
                .entries
                .iter()
                .find(|e| &e.name == name)
                .and_then(|e| e.mode)
                .map(|mode| format!("{mode:03o}"))
                .unwrap_or_default(),
            _ => String::new(),
        };
        let inputs = &self.inputs[side];
        inputs
            .name
            .update(cx, |input, cx| input.set_value(name, window, cx));
        inputs
            .sudo
            .update(cx, |input, cx| input.set_value("", window, cx));
        let focus = match prompt {
            Prompt::Sudo => Some(&inputs.sudo),
            Prompt::Delete(_) | Prompt::Replace(_) => None,
            _ => Some(&inputs.name),
        };
        if let Some(input) = focus {
            window.focus(&input.focus_handle(cx), cx);
        }
        self.panes[side].prompt = Some(prompt);
        self.panes[side].message = None;
        cx.notify();
    }

    fn confirm(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.inputs[side].name.read(cx).value().trim().to_string();
        let pane = &mut self.panes[side];
        let Some(prompt) = pane.prompt.take() else {
            return;
        };
        let prompt = match prompt {
            Prompt::Sudo => return self.elevate(side, window, cx),
            Prompt::Replace(batch) => return self.start(batch, side, true, window, cx),
            other => other,
        };
        let Some(store) = pane.store.clone() else {
            return;
        };
        let naming = matches!(prompt, Prompt::NewFolder | Prompt::Rename(_));
        if naming {
            let taken = pane.entries.iter().any(|e| e.name == name);
            if !files::safe_name(&name) || taken {
                pane.message = Some(
                    match taken {
                        true => "Ya existe algo con ese nombre",
                        false => "Nombre no admitido",
                    }
                    .into(),
                );
                pane.prompt = Some(prompt);
                return cx.notify();
            }
        }
        let mode = files::parse_mode(&name);
        if matches!(prompt, Prompt::Mode(_)) && mode.is_none() {
            pane.message = Some("Permisos: tres o cuatro cifras, p. ej. 644 o 755".into());
            pane.prompt = Some(prompt);
            return cx.notify();
        }
        let folder = pane.path.clone();
        pane.busy = true;
        cx.spawn_in(window, async move |this, cx| {
            let result = on_session(move || async move {
                match prompt {
                    Prompt::NewFolder => store.make_dir(&files::child(&folder, &name)).await,
                    Prompt::Rename(old) => {
                        let from = files::child(&folder, &old);
                        store.rename(&from, &files::child(&folder, &name)).await
                    }
                    Prompt::Delete(entries) => {
                        for entry in entries {
                            let path = files::child(&folder, &entry.name);
                            store.remove(&path, entry.directory).await?;
                        }
                        Ok(())
                    }
                    Prompt::Mode(file) => match mode {
                        Some(mode) => store.set_mode(&files::child(&folder, &file), mode).await,
                        None => Ok(()),
                    },
                    // Se resolvieron antes de llegar aquí.
                    Prompt::Sudo | Prompt::Replace(_) => Ok(()),
                }
            })
            .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.panes[side].message = result.err().map(|e| e.to_string().into());
                this.refresh(side, window, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn elevate(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.inputs[side].sudo.read(cx).value().to_string();
        self.inputs[side]
            .sudo
            .update(cx, |input, cx| input.set_value("", window, cx));
        let pane = &mut self.panes[side];
        let Some(remote) = pane.remote.clone() else {
            return;
        };
        let password = if typed.is_empty() {
            recall_sudo(&pane.sudo_key, cx).unwrap_or_else(|| pane.saved_password.clone())
        } else {
            typed
        };
        let used = password.clone();
        pane.busy = true;
        let generation = pane.generation;
        cx.spawn_in(window, async move |this, cx| {
            let elevated = on_session(move || async move { remote.elevate(&password).await }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                let pane = &mut this.panes[side];
                if pane.generation != generation {
                    return;
                }
                match elevated {
                    Ok(root) => {
                        remember_sudo(&pane.sudo_key, Some(used), cx);
                        pane.store = Some(match pane.scp {
                            true => Store::Scp(root),
                            false => Store::Sftp(root),
                        });
                        pane.message = None;
                        this.refresh(side, window, cx);
                    }
                    Err(error) => {
                        remember_sudo(&pane.sudo_key, None, cx);
                        this.failed(side, error.to_string(), cx);
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn elevated(&self, side: usize) -> bool {
        matches!(
            &self.panes[side].store,
            Some(Store::Sftp(r) | Store::Scp(r)) if r.is_elevated()
        )
    }

    /// Cambia de protocolo o vuelve a usuario normal sobre la misma conexión.
    fn use_remote(&mut self, side: usize, scp: bool, window: &mut Window, cx: &mut Context<Self>) {
        let elevated = self.elevated(side);
        let pane = &mut self.panes[side];
        let current = match &pane.store {
            Some(Store::Sftp(remote) | Store::Scp(remote)) if elevated => remote.clone(),
            _ => match &pane.remote {
                Some(remote) => remote.clone(),
                None => return,
            },
        };
        pane.scp = scp;
        pane.store = Some(match scp {
            true => Store::Scp(current),
            false => Store::Sftp(current),
        });
        pane.message = None;
        self.refresh(side, window, cx);
    }

    fn leave_admin(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) {
        let pane = &mut self.panes[side];
        let Some(remote) = pane.remote.clone() else {
            return;
        };
        pane.store = Some(match pane.scp {
            true => Store::Scp(remote),
            false => Store::Sftp(remote),
        });
        self.refresh(side, window, cx);
    }

    fn chooser(&self, side: usize, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let filter = self.inputs[side]
            .filter
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let row = |id: (&'static str, usize),
                   icon: IconName,
                   name: SharedString,
                   detail: SharedString,
                   cx: &mut Context<Self>| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_2()
                .rounded(cx.theme().radius)
                .cursor_pointer()
                .hover(|d| d.bg(cx.theme().secondary))
                .child(Icon::new(icon))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(div().text_sm().child(name))
                        .child(div().text_xs().text_color(muted).child(detail)),
                )
        };
        let local = row(
            ("local", side),
            IconName::Monitor,
            "Este equipo".into(),
            "Archivos locales".into(),
            cx,
        )
        .on_click(cx.listener(move |this, _, window, cx| this.open_local(side, window, cx)));
        let hosts: Vec<_> = self
            .hosts
            .iter()
            .filter(|h| {
                format!("{} {}", h.name, h.detail)
                    .to_lowercase()
                    .contains(&filter)
            })
            .map(|host| {
                let id = host.id;
                row(
                    ("host", id as usize),
                    IconName::Server,
                    host.name.clone(),
                    format!("{} · {}", host.protocol.label(), host.detail).into(),
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.choose(side, id, cx)))
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .overflow_hidden()
            .gap_2()
            .p_2()
            .child(Input::new(&self.inputs[side].filter))
            .child(
                div()
                    .id(("chooser", side))
                    .flex_1()
                    .overflow_y_scroll()
                    .child(local)
                    .children(hosts),
            )
    }

    fn prompt_row(&self, side: usize, prompt: &Prompt, cx: &mut Context<Self>) -> Div {
        let (label, action): (SharedString, &'static str) = match prompt {
            Prompt::NewFolder => ("Carpeta nueva".into(), "Crear"),
            Prompt::Rename(old) => (format!("Nuevo nombre de «{old}»").into(), "Renombrar"),
            Prompt::Delete(entries) => {
                let what = match entries.as_slice() {
                    [one] => format!("«{}»", one.name),
                    many => format!("{} elementos", many.len()),
                };
                let inside = if entries.iter().any(|e| e.directory) {
                    " y todo lo que contienen las carpetas"
                } else {
                    ""
                };
                (
                    format!("¿Borrar {what}{inside}? No se puede deshacer.").into(),
                    "Borrar",
                )
            }
            Prompt::Sudo => ("Abrir como administrador (sudo)".into(), "Elevar"),
            Prompt::Mode(name) => (format!("Permisos de «{name}»").into(), "Cambiar"),
            Prompt::Replace(batch) => {
                let what = match batch.taken.len() {
                    1 => format!(
                        "«{}» ya existe",
                        batch.taken.iter().next().map_or("", |n| n)
                    ),
                    many => format!("{many} elementos ya existen"),
                };
                (
                    format!("{what} en el destino. Las carpetas se combinan.").into(),
                    "Reemplazar",
                )
            }
        };
        let confirm = Button::new("confirm")
            .small()
            .label(action)
            .map(|b| match prompt {
                Prompt::Delete(_) | Prompt::Replace(_) => b.danger(),
                _ => b.primary(),
            })
            .on_click(cx.listener(move |this, _, window, cx| this.confirm(side, window, cx)));
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(div().text_sm().child(label))
            .map(|d| match prompt {
                Prompt::Delete(_) | Prompt::Replace(_) => d,
                Prompt::Sudo => d.child(Input::new(&self.inputs[side].sudo).mask_toggle()),
                _ => d.child(Input::new(&self.inputs[side].name)),
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(confirm)
                    .when(matches!(prompt, Prompt::Replace(_)), |d| {
                        d.child(
                            Button::new("skip")
                                .small()
                                .primary()
                                .label("Omitir los existentes")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if let Some(Prompt::Replace(batch)) =
                                        this.panes[side].prompt.take()
                                    {
                                        this.start(batch, side, false, window, cx);
                                    }
                                })),
                        )
                    })
                    .child(
                        Button::new("dismiss")
                            .small()
                            .outline()
                            .label("Cancelar")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.panes[side].prompt = None;
                                cx.notify();
                            })),
                    ),
            )
    }

    fn pane(&self, side: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let muted = cx.theme().muted_foreground;
        let pane = &self.panes[side];
        let choosing = pane.store.is_none() && pane.host.is_none();
        let admin = self.elevated(side);
        let tool = |id: &'static str, icon: IconName, tip: &'static str| -> Button {
            Button::new(id)
                .ghost()
                .small()
                .icon(icon)
                .tooltip(tip)
                .accessibility_label(tip)
        };
        let header =
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(if choosing {
                            SharedString::from("Elige qué abrir")
                        } else {
                            pane.title.clone()
                        }),
                )
                .when(admin, |d| {
                    d.child(
                        div()
                            .px_2()
                            .rounded(cx.theme().radius)
                            .bg(cx.theme().warning)
                            .text_color(cx.theme().background)
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .child("sudo · root"),
                    )
                })
                .when(pane.remote.is_some(), |d| {
                    let protocol = |id: &'static str, label: &'static str, scp: bool| {
                        Button::new(id)
                            .xsmall()
                            .outline()
                            .label(label)
                            .selected(pane.scp == scp)
                    };
                    d.child(protocol("sftp", "SFTP", false).on_click(cx.listener(
                        move |this, _, window, cx| this.use_remote(side, false, window, cx),
                    )))
                    .child(protocol("scp", "SCP", true).on_click(cx.listener(
                        move |this, _, window, cx| this.use_remote(side, true, window, cx),
                    )))
                    .child(
                        Button::new("admin")
                            .xsmall()
                            .outline()
                            .label(if admin {
                                "Salir de admin"
                            } else {
                                "Como administrador"
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if this.elevated(side) {
                                    this.leave_admin(side, window, cx);
                                } else if recall_sudo(&this.panes[side].sudo_key, cx).is_some() {
                                    this.elevate(side, window, cx);
                                } else {
                                    this.ask(side, Prompt::Sudo, window, cx);
                                }
                            })),
                    )
                })
                .when(!choosing, |d| {
                    d.child(
                        Button::new("change")
                            .xsmall()
                            .ghost()
                            .label("Cambiar")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.reset(side, SharedString::default(), None);
                                cx.notify();
                            })),
                    )
                });
        let frame = div()
            .id(("pane", side))
            .flex()
            .flex_col()
            .flex_1()
            .h_full()
            .overflow_hidden()
            .border_1()
            .border_color(if admin {
                cx.theme().warning
            } else {
                cx.theme().border
            })
            .rounded(cx.theme().radius)
            .child(header);
        if choosing {
            return frame.child(self.chooser(side, cx));
        }
        if let Some(unknown) = &pane.unknown {
            return frame.child(trust_notice(unknown, cx));
        }
        let message = pane.message.clone().map(|message| {
            div()
                .px_3()
                .py_1()
                .text_sm()
                .text_color(cx.theme().warning)
                .child(message)
        });
        let selected = pane.selected.len();
        let toolbar = div()
            .flex()
            .items_center()
            .gap_1()
            .p_2()
            .child(
                tool("up", IconName::ArrowUp, "Carpeta superior")
                    .on_click(cx.listener(move |this, _, window, cx| this.up(side, window, cx))),
            )
            .child(div().flex_1().child(Input::new(&self.inputs[side].path)))
            .child(
                tool("reload", IconName::RefreshCw, "Actualizar").on_click(
                    cx.listener(move |this, _, window, cx| this.refresh(side, window, cx)),
                ),
            )
            .child(
                tool("new-folder", IconName::FolderPlus, "Carpeta nueva").on_click(cx.listener(
                    move |this, _, window, cx| this.ask(side, Prompt::NewFolder, window, cx),
                )),
            )
            .child(
                tool("rename", IconName::Pencil, "Renombrar")
                    .disabled(selected != 1)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(entry) = this.chosen(side).pop() {
                            this.ask(side, Prompt::Rename(entry.name), window, cx);
                        }
                    })),
            )
            .child(
                tool("delete", IconName::Trash, "Borrar")
                    .disabled(selected == 0)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let entries = this.chosen(side);
                        this.ask(side, Prompt::Delete(entries), window, cx);
                    })),
            )
            .when(pane.store.as_ref().is_some_and(Store::can_set_mode), |d| {
                d.child(
                    tool("mode", IconName::Lock, "Permisos")
                        .disabled(selected != 1)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if let Some(entry) = this.chosen(side).pop() {
                                this.ask(side, Prompt::Mode(entry.name), window, cx);
                            }
                        })),
                )
            });
        let rows = pane.entries.iter().enumerate().map(|(index, entry)| {
            let dragged = Dragged {
                side,
                name: entry.name.clone(),
            };
            div()
                .id(("row", index))
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1()
                .text_sm()
                .cursor_pointer()
                .hover(|d| d.bg(cx.theme().secondary))
                .when(pane.selected.contains(&entry.name), |d| {
                    d.bg(cx.theme().secondary).text_color(cx.theme().primary)
                })
                .child(Icon::new(if entry.directory {
                    IconName::Folder
                } else {
                    IconName::File
                }))
                .child(div().flex_1().truncate().child(entry.name.clone()))
                .children(
                    entry
                        .mode
                        .map(|m| div().text_xs().text_color(muted).child(format!("{m:03o}"))),
                )
                .when(!entry.directory, |d| {
                    d.child(div().text_xs().text_color(muted).child(bytes(entry.size)))
                })
                .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    this.click(side, index, event, window, cx)
                }))
        });
        let footer = div()
            .flex()
            .items_center()
            .gap_2()
            .p_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(muted)
                    .child(if pane.busy {
                        "Cargando…".to_string()
                    } else {
                        format!("{} elementos · {selected} elegidos", pane.entries.len())
                    }),
            )
            .child(
                Button::new("copy")
                    .small()
                    .primary()
                    .icon(if side == 0 {
                        IconName::ArrowRight
                    } else {
                        IconName::ArrowLeft
                    })
                    .label("Copiar al otro panel")
                    .disabled(selected == 0 || self.panes[1 - side].store.is_none())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let entries = this.chosen(side);
                        this.copy_across(side, entries, window, cx);
                    })),
            );
        frame
            .on_drop(cx.listener(move |this, dragged: &Dragged, window, cx| {
                this.dropped(side, dragged, window, cx)
            }))
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                this.dropped_paths(side, paths, window, cx)
            }))
            .child(toolbar)
            .children(message)
            .child(
                div()
                    .id(("rows", side))
                    .flex_1()
                    .overflow_y_scroll()
                    .children(rows),
            )
            .children(pane.prompt.as_ref().map(|p| self.prompt_row(side, p, cx)))
            .child(footer)
    }

    fn queue(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let muted = cx.theme().muted_foreground;
        let rows = self.jobs.iter().rev().map(|job| {
            let id = job.id;
            let copied = job.done.load(Ordering::Relaxed);
            let (status, color): (String, Hsla) = match &job.state {
                State::Waiting => ("En espera".into(), muted),
                State::Running if job.entry.directory => {
                    (format!("Copiando… {}", bytes(copied)), cx.theme().primary)
                }
                State::Running => (
                    format!("Copiando… {} de {}", bytes(copied), bytes(job.entry.size)),
                    cx.theme().primary,
                ),
                State::Done => ("Listo".into(), cx.theme().success),
                State::Failed(error) => (error.to_string(), cx.theme().warning),
            };
            let active = matches!(job.state, State::Waiting | State::Running);
            let failed = matches!(job.state, State::Failed(_));
            div()
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_1()
                .text_xs()
                .child(
                    div()
                        .w(px(260.))
                        .truncate()
                        .child(format!("{} → {}", job.entry.name, job.into)),
                )
                .child(div().flex_1().truncate().text_color(color).child(status))
                .when(failed, |d| {
                    d.child(
                        Button::new(("retry", id))
                            .xsmall()
                            .outline()
                            .label("Reintentar")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.retry_job(id, window, cx)
                            })),
                    )
                })
                .when(active, |d| {
                    d.child(
                        Button::new(("cancel", id))
                            .xsmall()
                            .ghost()
                            .icon(IconName::X)
                            .tooltip("Cancelar")
                            .accessibility_label("Cancelar")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(job) = this.jobs.iter_mut().find(|j| j.id == id) {
                                    match job.cancel.take() {
                                        // En marcha: soltar el emisor la corta.
                                        Some(cancel) => drop(cancel),
                                        None => {
                                            job.state = State::Failed("cancelado".into());
                                        }
                                    }
                                }
                                this.run_next(window, cx);
                                cx.notify();
                            })),
                    )
                })
        });
        let finished = self
            .jobs
            .iter()
            .any(|j| !matches!(j.state, State::Waiting | State::Running));
        div()
            .id("queue")
            .flex()
            .flex_col()
            .h(px(130.))
            .flex_none()
            .overflow_y_scroll()
            .border_1()
            .border_color(cx.theme().border)
            .rounded(cx.theme().radius)
            .child(
                div()
                    .flex()
                    .items_center()
                    .px_3()
                    .py_1()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(muted)
                            .child("Transferencias · también puedes arrastrar entre paneles"),
                    )
                    .when(finished, |d| {
                        d.child(
                            Button::new("clear")
                                .xsmall()
                                .ghost()
                                .label("Limpiar")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.jobs.retain(|j| {
                                        matches!(j.state, State::Waiting | State::Running)
                                    });
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .children(rows)
    }
}

impl Render for TransferView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .size_full()
            .gap_2()
            .p_2()
            .child(
                div()
                    .flex()
                    .flex_1()
                    .overflow_hidden()
                    .gap_2()
                    .child(self.pane(0, cx))
                    .child(self.pane(1, cx)),
            )
            .child(self.queue(cx))
    }
}
