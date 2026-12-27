//! Herramientas del panel que leen datos vivos: Monitor, Procesos, Docker y Archivos (SFTP).
//! La vista existe solo mientras está abierta: al soltarla se detienen sus consultas.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme, Disableable, Sizable};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pudu_core::files::{self, Entry, Store, safe_name};
use pudu_core::model::Target;
use pudu_core::monitor::{self, Disk, Sample};
use pudu_core::ssh::{Remote, SshError};
use zeroize::Zeroizing;

use crate::terminal::{RUNTIME, TrustHost, Unknown, trust_notice, unknown_of};

#[derive(Clone)]
pub enum Source {
    Local,
    Remote(Remote),
    /// Servidor FTP o WebDAV.
    Store(Store),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Monitor,
    Processes,
    Docker,
    Files,
    History,
}

/// Contraseñas de sudo que funcionaron, por `usuario@host:puerto`. Solo en memoria: se
/// olvidan al bloquear o cerrar Pudu.
#[derive(Default)]
pub struct SudoMemory(HashMap<String, Zeroizing<String>>);

impl Global for SudoMemory {}

pub fn sudo_key(target: &Target) -> String {
    format!("{}@{}:{}", target.user, target.host, target.port)
}

pub fn recall_sudo(key: &str, cx: &App) -> Option<String> {
    let memory = cx.try_global::<SudoMemory>()?;
    memory.0.get(key).map(|p| p.to_string())
}

pub fn remember_sudo(key: &str, password: Option<String>, cx: &mut App) {
    let memory = cx.default_global::<SudoMemory>();
    match password {
        Some(password) => memory.0.insert(key.to_string(), Zeroizing::new(password)),
        None => memory.0.remove(key),
    };
}

/// Comando del historial que se quiere escribir en la terminal.
pub struct Insert(pub String);

const HISTORY: usize = 40;
const EVERY: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Metrics {
    cpu: VecDeque<f32>,
    memory: VecDeque<f32>,
    received: VecDeque<f32>,
    sent: VecDeque<f32>,
    used: u64,
    total: u64,
    disks: Vec<Disk>,
    system: String,
}

pub struct Live {
    kind: Kind,
    source: Source,
    metrics: Metrics,
    rows: Vec<Vec<String>>,
    path: String,
    entries: Vec<Entry>,
    busy: bool,
    message: Option<String>,
    /// Contraseña para sudo: la escrita aquí o, si está vacía, la guardada del host.
    sudo_input: Entity<InputState>,
    saved_password: Option<String>,
    /// Con qué nombre se recuerda la contraseña de sudo de este host.
    host: String,
    elevated: bool,
    unknown: Option<Unknown>,
    focus: FocusHandle,
    _poll: Option<Task<()>>,
}

impl EventEmitter<TrustHost> for Live {}
impl EventEmitter<Insert> for Live {}

/// Como `on_runtime`, conservando el motivo para poder pedir confirmación de la huella.
/// Recibe quién crea el trabajo: así corre en un solo hilo y no exige que sea `Send`.
pub async fn on_session<T, F>(work: impl FnOnce() -> F + Send + 'static) -> Result<T, SshError>
where
    T: Send + 'static,
    F: Future<Output = Result<T, SshError>>,
{
    let broken = |e: String| SshError::Command(e);
    let runtime = RUNTIME.as_ref().map_err(|e| broken(e.to_string()))?;
    let handle = runtime.handle().clone();
    runtime
        .spawn_blocking(move || handle.block_on(work()))
        .await
        .map_err(|e| broken(e.to_string()))?
}

/// Red y SFTP corren en tokio; GPUI solo espera el resultado.
async fn on_runtime<T: Send + 'static>(
    work: impl Future<Output = Result<T, String>> + Send + 'static,
) -> Result<T, String> {
    let runtime = RUNTIME.as_ref().map_err(|e| e.to_string())?;
    runtime.spawn(work).await.map_err(|e| e.to_string())?
}

fn push(series: &mut VecDeque<f32>, value: f32) {
    series.push_back(value);
    if series.len() > HISTORY {
        series.pop_front();
    }
}

pub fn bytes(value: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut size = value as f64;
    let mut unit = 0;
    while size >= 1024. && unit < UNITS.len() - 1 {
        size /= 1024.;
        unit += 1;
    }
    let decimals = usize::from(unit > 0 && size < 100.);
    format!("{size:.decimals$} {}", UNITS[unit])
}

/// Lectura local; conserva el estado que sysinfo necesita entre muestras.
struct Local {
    system: sysinfo::System,
    networks: sysinfo::Networks,
}

impl Local {
    fn new() -> Result<Self, String> {
        Ok(Local {
            system: sysinfo::System::new_all().map_err(|e| e.to_string())?,
            networks: sysinfo::Networks::new_with_refreshed_list().map_err(|e| e.to_string())?,
        })
    }

    /// Devuelve CPU %, bytes recibidos y enviados desde la muestra anterior, y lo acumulado.
    fn sample(&mut self) -> Result<(f32, u64, u64, Sample), String> {
        self.system.refresh_cpu_usage();
        self.system.refresh_memory();
        self.networks.refresh(true);
        let (received, sent) = self.networks.iter().fold((0, 0), |(r, s), (_, n)| {
            (r + n.received(), s + n.transmitted())
        });
        let disks = sysinfo::Disks::new_with_refreshed_list()
            .map_err(|e| e.to_string())?
            .iter()
            .map(|d| Disk {
                mount: d.mount_point().display().to_string(),
                used: d.total_space().saturating_sub(d.available_space()),
                total: d.total_space(),
            })
            .collect();
        let sample = Sample {
            mem_used: self.system.used_memory(),
            mem_total: self.system.total_memory(),
            disks,
            system: sysinfo::System::long_os_version().unwrap_or_default(),
            ..Sample::default()
        };
        Ok((self.system.global_cpu_usage(), received, sent, sample))
    }
}

impl Live {
    pub fn new(
        kind: Kind,
        source: Source,
        sudo_input: Entity<InputState>,
        saved_password: Option<String>,
        host: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut live = Live {
            kind,
            source,
            metrics: Metrics::default(),
            rows: Vec::new(),
            path: ".".into(),
            entries: Vec::new(),
            busy: false,
            message: None,
            sudo_input,
            saved_password,
            // Si ya se elevó antes en este host, no se vuelve a preguntar.
            elevated: kind == Kind::Docker && recall_sudo(&host, cx).is_some(),
            host,
            unknown: None,
            focus: cx.focus_handle(),
            _poll: None,
        };
        match kind {
            Kind::Monitor => live.monitor(cx),
            Kind::Files => live.list(".".into(), cx),
            Kind::History => live.history(cx),
            Kind::Processes | Kind::Docker => live.table(cx),
        }
        live
    }

    fn monitor(&mut self, cx: &mut Context<Self>) {
        let source = self.source.clone();
        self._poll = Some(cx.spawn(async move |this, cx| {
            let mut local: Option<Local> = None;
            let mut previous: Option<Sample> = None;
            loop {
                let result = match &source {
                    Source::Store(_) => return,
                    Source::Local => {
                        let taken = local.take();
                        let (state, result) = cx
                            .background_spawn(async move {
                                match taken.map_or_else(Local::new, Ok) {
                                    Ok(mut state) => {
                                        let result = state.sample();
                                        (Some(state), result)
                                    }
                                    Err(error) => (None, Err(error)),
                                }
                            })
                            .await;
                        local = state;
                        result
                            .map(|(cpu, received, sent, s)| (Some(cpu), Some((received, sent)), s))
                    }
                    Source::Remote(remote) => {
                        let remote = remote.clone();
                        on_runtime(async move {
                            let text = remote
                                .exec(monitor::COMMAND)
                                .await
                                .map_err(|e| e.to_string())?;
                            monitor::parse(&text).ok_or_else(|| {
                                "No disponible: el monitor solo admite hosts Linux".to_string()
                            })
                        })
                        .await
                        .map(|now| {
                            let cpu = previous.as_ref().map(|before| {
                                let total = now.cpu_total.saturating_sub(before.cpu_total).max(1);
                                100. * now.cpu_busy.saturating_sub(before.cpu_busy) as f32
                                    / total as f32
                            });
                            let net = previous.as_ref().map(|before| {
                                (
                                    now.received.saturating_sub(before.received),
                                    now.sent.saturating_sub(before.sent),
                                )
                            });
                            previous = Some(now.clone());
                            (cpu, net, now)
                        })
                    }
                };
                let alive = this.update(cx, |this, cx| {
                    match result {
                        Ok((cpu, net, sample)) => {
                            this.message = None;
                            let m = &mut this.metrics;
                            if let Some(cpu) = cpu {
                                push(&mut m.cpu, cpu);
                            }
                            if let Some((received, sent)) = net {
                                push(&mut m.received, received as f32 / EVERY.as_secs_f32());
                                push(&mut m.sent, sent as f32 / EVERY.as_secs_f32());
                            }
                            push(
                                &mut m.memory,
                                100. * sample.mem_used as f32 / sample.mem_total.max(1) as f32,
                            );
                            (m.used, m.total, m.disks, m.system) = (
                                sample.mem_used,
                                sample.mem_total,
                                sample.disks,
                                sample.system,
                            );
                        }
                        Err(error) => this.message = Some(error),
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
                cx.background_executor().timer(EVERY).await;
            }
        }));
    }

    /// Procesos o contenedores: una tabla que se pide al abrir y con «Actualizar».
    fn table(&mut self, cx: &mut Context<Self>) {
        const DOCKER: [&str; 3] = ["ps", "--format", "{{.Names}}\t{{.Image}}\t{{.Status}}"];
        let (kind, source) = (self.kind, self.source.clone());
        self.busy = true;
        self.message = None;
        let password = self.elevated.then(|| {
            recall_sudo(&self.host, cx)
                .or_else(|| self.saved_password.clone())
                .unwrap_or_default()
        });
        let used = password.clone();
        cx.spawn(async move |this, cx| {
            let result: Result<Vec<Vec<String>>, String> = match source {
                Source::Store(_) => return,
                Source::Local => {
                    cx.background_spawn(async move {
                        if kind == Kind::Processes {
                            let system = sysinfo::System::new_all().map_err(|e| e.to_string())?;
                            let mut all: Vec<_> = system.processes().values().collect();
                            all.sort_by_key(|p| std::cmp::Reverse(p.memory()));
                            return Ok(all
                                .iter()
                                .take(40)
                                .map(|p| {
                                    vec![
                                        p.name().to_string_lossy().into_owned(),
                                        p.pid().to_string(),
                                        bytes(p.memory()),
                                    ]
                                })
                                .collect());
                        }
                        let mut command = std::process::Command::new("docker");
                        command.args(DOCKER);
                        #[cfg(windows)]
                        std::os::windows::process::CommandExt::creation_flags(
                            &mut command,
                            0x0800_0000,
                        );
                        let output = command
                            .output()
                            .map_err(|e| format!("No se pudo ejecutar docker: {e}"))?;
                        if !output.status.success() {
                            return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
                        }
                        Ok(rows(&String::from_utf8_lossy(&output.stdout)))
                    })
                    .await
                }
                Source::Remote(remote) => {
                    on_runtime(async move {
                        let command = if kind == Kind::Processes {
                            "ps -eo comm=,pid=,rss= --sort=-rss | head -n 40".to_string()
                        } else {
                            format!("docker {} {} '{}'", DOCKER[0], DOCKER[1], DOCKER[2])
                        };
                        let text = match password {
                            // `-p ''` evita que el aviso de sudo se mezcle con los errores.
                            Some(password) => {
                                let command = format!("sudo -S -p '' {command}");
                                remote
                                    .exec_input(&command, format!("{password}\n").as_bytes())
                                    .await
                            }
                            None => remote.exec(&command).await,
                        }
                        .map_err(|e| e.to_string())?;
                        Ok(if kind == Kind::Processes {
                            text.lines()
                                .filter_map(|line| {
                                    let mut fields: Vec<&str> = line.split_whitespace().collect();
                                    let rss: u64 = fields.pop()?.parse().ok()?;
                                    let pid = fields.pop()?.to_string();
                                    Some(vec![fields.join(" "), pid, bytes(rss * 1024)])
                                })
                                .collect()
                        } else {
                            rows(&text)
                        })
                    })
                    .await
                }
            };
            // Falla solo si el panel ya se cerró.
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(rows) => {
                        this.rows = rows;
                        if used.is_some() {
                            remember_sudo(&this.host, used, cx);
                        }
                    }
                    Err(error) => {
                        if used.is_some() {
                            remember_sudo(&this.host, None, cx);
                        }
                        this.message = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Toma la contraseña escrita y vacía el campo, que comparten todas las pestañas.
    fn use_sudo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.sudo_input.read(cx).value().to_string();
        self.sudo_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        let typed = (!typed.is_empty()).then_some(typed);
        remember_sudo(&self.host, typed, cx);
        self.elevated = true;
        self.table(cx);
    }

    fn store(&self) -> Option<Store> {
        match &self.source {
            Source::Local => None,
            Source::Remote(remote) => Some(Store::Sftp(remote.clone())),
            Source::Store(store) => Some(store.clone()),
        }
    }

    fn list(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(store) = self.store() else {
            self.message =
                Some("Archivos muestra el host remoto; para lo local usa tu explorador.".into());
            return;
        };
        self.busy = true;
        self.message = None;
        cx.spawn(async move |this, cx| {
            let result = on_session(move || async move { store.list(&path).await }).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok((path, entries)) => (this.path, this.entries) = (path, entries),
                    Err(error) => match unknown_of(&error) {
                        Some(unknown) => this.unknown = Some(unknown),
                        None => this.message = Some(error.to_string()),
                    },
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Últimos comandos del shell, el más reciente primero.
    fn history(&mut self, cx: &mut Context<Self>) {
        let source = self.source.clone();
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let text = match source {
                Source::Remote(remote) => {
                    const COMMAND: &str =
                        "cat ~/.bash_history ~/.zsh_history 2>/dev/null | tail -n 400";
                    on_session(move || async move { remote.exec(COMMAND).await })
                        .await
                        .map_err(|e| e.to_string())
                }
                Source::Local => cx.background_spawn(async move { local_history() }).await,
                Source::Store(_) => return,
            };
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match text {
                    Ok(text) => this.rows = recent(&text),
                    Err(error) => this.message = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn child(&self, name: &str) -> String {
        files::child(&self.path, name)
    }

    fn transfer(
        &mut self,
        work: impl Future<Output = Result<String, String>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.busy = true;
        self.message = Some("Transfiriendo…".into());
        cx.spawn(async move |this, cx| {
            let result = on_runtime(work).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                let (Ok(text) | Err(text)) = result;
                let path = this.path.clone();
                this.list(path, cx);
                this.message = Some(text);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn download(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(store) = self.store() else {
            return;
        };
        let Some(folder) =
            directories::UserDirs::new().and_then(|d| d.download_dir().map(Path::to_path_buf))
        else {
            self.message = Some("No se encontró la carpeta de descargas".into());
            return;
        };
        // El nombre lo decide el servidor: no puede salirse de la carpeta.
        if !safe_name(&name) {
            self.message = Some(format!("Nombre de archivo no admitido: {name}"));
            return;
        }
        let source = self.child(&name);
        self.transfer(
            async move {
                let target = free_name(&folder, &name);
                files::fetch(&store, &source, &target, Default::default())
                    .await
                    .map_err(|e| format!("Descarga incompleta: {e}"))?;
                Ok(format!("Guardado en {}", target.display()))
            },
            cx,
        );
    }

    fn upload(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.store() else {
            return;
        };
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Subir".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let Some(local) = paths.into_iter().next() else {
                    return;
                };
                let Some(name) = local.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                    return;
                };
                if this.entries.iter().any(|e| e.name == name) {
                    this.message = Some(format!(
                        "«{name}» ya existe en el servidor; no se sobrescribe."
                    ));
                    return cx.notify();
                }
                let target = this.child(&name);
                this.transfer(
                    async move {
                        let from = tokio::fs::File::open(&local)
                            .await
                            .map_err(|e| e.to_string())?;
                        let length = from.metadata().await.map_err(|e| e.to_string())?.len();
                        store
                            .upload(&target, from, length)
                            .await
                            .map_err(|e| format!("Subida incompleta: {e}"))?;
                        Ok(format!("Subido a {target}"))
                    },
                    cx,
                );
            });
        })
        .detach();
    }
}

fn local_history() -> Result<String, String> {
    let base = directories::BaseDirs::new().ok_or("No se encontró la carpeta del usuario")?;
    let file = if cfg!(windows) {
        base.data_dir()
            .join("Microsoft/Windows/PowerShell/PSReadLine/ConsoleHost_history.txt")
    } else {
        base.home_dir().join(".bash_history")
    };
    let bytes = std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Sin repetidos, lo último primero; las marcas de tiempo de bash y zsh se quitan.
fn recent(text: &str) -> Vec<Vec<String>> {
    let mut seen = std::collections::HashSet::new();
    text.lines()
        .rev()
        .map(|line| match line.strip_prefix(": ") {
            Some(zsh) => zsh.split_once(';').map_or(line, |(_, command)| command),
            None => line,
        })
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#') && seen.insert(*line))
        .take(150)
        .map(|line| vec![line.to_string()])
        .collect()
}

fn rows(text: &str) -> Vec<Vec<String>> {
    text.lines()
        .map(|line| line.split('\t').map(str::to_string).collect())
        .collect()
}

/// No pisa descargas anteriores: `nombre`, `1-nombre`, `2-nombre`…
fn free_name(folder: &Path, name: &str) -> PathBuf {
    let mut path = folder.join(name);
    let mut n = 0;
    while path.exists() {
        n += 1;
        path = folder.join(format!("{n}-{name}"));
    }
    path
}

fn sparkline(values: Vec<f32>, top: f32, color: u32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            if values.len() < 2 {
                return;
            }
            let step = bounds.size.width / (HISTORY - 1) as f32;
            let at = |i: usize, v: f32| {
                let x = bounds.origin.x + step * (HISTORY - values.len() + i) as f32;
                let y = bounds.origin.y + bounds.size.height * (1. - (v / top).clamp(0., 1.));
                point(x, y)
            };
            let bottom = bounds.origin.y + bounds.size.height;
            let mut area = PathBuilder::fill();
            let mut line = PathBuilder::stroke(px(1.5));
            area.move_to(point(at(0, 0.).x, bottom));
            line.move_to(at(0, values[0]));
            for (i, v) in values.iter().enumerate() {
                area.line_to(at(i, *v));
                line.line_to(at(i, *v));
            }
            area.line_to(point(at(values.len() - 1, 0.).x, bottom));
            // Un trazo degenerado no se puede construir; en ese caso no hay nada que pintar.
            if let Ok(path) = area.build() {
                window.paint_path(path, rgba(color << 8 | 0x2a));
            }
            if let Ok(path) = line.build() {
                window.paint_path(path, rgb(color));
            }
        },
    )
    .w_full()
    .h(px(40.))
}

fn chart(
    label: &'static str,
    value: String,
    series: &VecDeque<f32>,
    top: f32,
    color: u32,
    cx: &App,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .p_3()
        .border_b_1()
        .border_color(cx.theme().border)
        .child(
            div()
                .flex()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(label),
                )
                .child(div().font_weight(FontWeight::BOLD).child(value)),
        )
        .child(sparkline(series.iter().copied().collect(), top, color))
}

impl Focusable for Live {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Live {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        if let Some(unknown) = &self.unknown {
            return div()
                .id("live")
                .size_full()
                .child(trust_notice(unknown, cx));
        }
        let message = self.message.clone().map(|m| {
            div()
                .p_3()
                .text_sm()
                .text_color(cx.theme().warning)
                .child(m)
        });
        let body = div()
            .id("live")
            .flex()
            .flex_col()
            .size_full()
            .overflow_y_scroll()
            .children(message);
        match self.kind {
            Kind::Monitor => {
                let m = &self.metrics;
                let last = |s: &VecDeque<f32>| s.back().copied();
                let rate = |s: &VecDeque<f32>| {
                    last(s).map_or("—".into(), |v| format!("{}/s", bytes(v as u64)))
                };
                let peak = |s: &VecDeque<f32>| s.iter().copied().fold(1024., f32::max);
                let disks = m.disks.iter().map(|d| {
                    let share = (d.used as f32 / d.total.max(1) as f32).clamp(0., 1.);
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .text_xs()
                                .child(d.mount.clone())
                                .child(div().text_color(muted).child(format!(
                                    "{} / {}",
                                    bytes(d.used),
                                    bytes(d.total)
                                ))),
                        )
                        .child(
                            div()
                                .h(px(4.))
                                .w_full()
                                .rounded_full()
                                .bg(cx.theme().border)
                                .child(div().h_full().w(relative(share)).rounded_full().bg(
                                    if share > 0.8 {
                                        cx.theme().warning
                                    } else {
                                        cx.theme().primary
                                    },
                                )),
                        )
                });
                body.child(chart(
                    "CPU",
                    last(&m.cpu).map_or("—".into(), |v| format!("{v:.1} %")),
                    &m.cpu,
                    100.,
                    0xf87171,
                    cx,
                ))
                .child(chart(
                    "MEMORIA",
                    format!("{} / {}", bytes(m.used), bytes(m.total)),
                    &m.memory,
                    100.,
                    0x4ade80,
                    cx,
                ))
                .child(chart(
                    "RED ENTRADA",
                    rate(&m.received),
                    &m.received,
                    peak(&m.received),
                    0x60a5fa,
                    cx,
                ))
                .child(chart(
                    "RED SALIDA",
                    rate(&m.sent),
                    &m.sent,
                    peak(&m.sent),
                    0xfbbf24,
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_3()
                        .child(div().text_xs().text_color(muted).child("DISCO"))
                        .children(disks)
                        .child(
                            div()
                                .pt_2()
                                .text_xs()
                                .text_color(muted)
                                .child(m.system.clone()),
                        ),
                )
            }
            Kind::Processes | Kind::Docker => {
                let empty = self.rows.is_empty() && !self.busy && self.message.is_none();
                let rows = self.rows.iter().map(|row| {
                    div().flex().gap_2().px_3().py_1().text_xs().children(
                        row.iter().enumerate().map(|(i, cell)| {
                            div()
                                .truncate()
                                .when(i == 0, |d| d.flex_1())
                                .when(i > 0, |d| d.text_color(muted).max_w(px(110.)))
                                .child(cell.clone())
                        }),
                    )
                });
                // Sin permiso sobre el socket de Docker: se ofrece repetir como administrador.
                let denied = matches!(self.source, Source::Remote(_))
                    && self.kind == Kind::Docker
                    && self
                        .message
                        .as_ref()
                        .is_some_and(|m| m.contains("permission denied") || self.elevated);
                body.when(denied, |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .px_3()
                            .pb_2()
                            .child(div().text_xs().text_color(muted).child(
                                "Tu usuario no puede usar Docker. Puedes verlo con sudo; la \
                                 contraseña viaja cifrada por la sesión y no queda en la orden.",
                            ))
                            .child(Input::new(&self.sudo_input).mask_toggle())
                            .child(
                                Button::new("sudo")
                                    .small()
                                    .primary()
                                    .label("Ver con sudo")
                                    .disabled(self.busy)
                                    .on_click(
                                        cx.listener(|this, _, window, cx| {
                                            this.use_sudo(window, cx)
                                        }),
                                    ),
                            ),
                    )
                })
                .child(
                    div().p_2().child(
                        Button::new("refresh")
                            .small()
                            .outline()
                            .label(if self.busy {
                                "Cargando…"
                            } else {
                                "Actualizar"
                            })
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, _, cx| this.table(cx))),
                    ),
                )
                .when(empty, |d| {
                    d.child(
                        div()
                            .p_3()
                            .text_sm()
                            .text_color(muted)
                            .child("Sin resultados."),
                    )
                })
                .children(rows)
            }
            Kind::History => {
                let commands = self.rows.iter().enumerate().map(|(index, row)| {
                    let command = row.first().cloned().unwrap_or_default();
                    let insert = command.clone();
                    div()
                        .id(("command", index))
                        .px_3()
                        .py_1()
                        .text_xs()
                        .truncate()
                        .cursor_pointer()
                        .hover(|d| d.bg(cx.theme().secondary))
                        .child(command)
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(Insert(insert.clone()))))
                });
                body.child(
                    div()
                        .p_3()
                        .text_xs()
                        .text_color(muted)
                        .child("Un clic escribe el comando sin ejecutarlo."),
                )
                .children(commands)
            }
            Kind::Files => {
                if matches!(self.source, Source::Local) {
                    return body;
                }
                let entries = self.entries.iter().enumerate().map(|(index, entry)| {
                    let (name, directory) = (entry.name.clone(), entry.directory);
                    div()
                        .id(("entry", index))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_1()
                        .text_sm()
                        .cursor_pointer()
                        .hover(|d| d.bg(cx.theme().secondary))
                        .child(gpui_kit::component::Icon::new(if directory {
                            IconName::Folder
                        } else {
                            IconName::File
                        }))
                        .child(div().flex_1().truncate().child(entry.name.clone()))
                        .when(!directory, |d| {
                            d.child(div().text_xs().text_color(muted).child(bytes(entry.size)))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.busy {
                            } else if directory {
                                let path = this.child(&name);
                                this.list(path, cx);
                            } else {
                                this.download(name.clone(), cx);
                            }
                        }))
                });
                body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .p_2()
                        .child(
                            Button::new("up")
                                .small()
                                .ghost()
                                .icon(IconName::ArrowUp)
                                .tooltip("Carpeta superior")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let path = this.child("..");
                                    this.list(path, cx);
                                })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .text_xs()
                                .text_color(muted)
                                .child(self.path.clone()),
                        )
                        .child(
                            Button::new("upload")
                                .small()
                                .outline()
                                .icon(IconName::Upload)
                                .label("Subir")
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, _, cx| this.upload(cx))),
                        ),
                )
                .child(
                    div()
                        .px_3()
                        .text_xs()
                        .text_color(muted)
                        .child("Un clic en un archivo lo descarga."),
                )
                .children(entries)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{free_name, recent};

    #[test]
    fn history_is_newest_first_without_repeats() {
        let rows = recent("#1700000000\nls\n: 1700000001:0;cd /tmp\nls\n\n");
        assert_eq!(rows, [["ls"], ["cd /tmp"]]);
    }

    #[test]
    fn downloads_never_overwrite() {
        let folder = std::env::temp_dir().join(format!("pudu-test-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("a.txt"), "x").unwrap();
        assert_eq!(free_name(&folder, "a.txt"), folder.join("1-a.txt"));
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
