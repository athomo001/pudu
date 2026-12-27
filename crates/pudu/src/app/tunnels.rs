//! Túneles guardados: se encienden sin abrir una terminal.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::Input;
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pudu_core::model::{Data, Id, Protocol, Target, Tunnel, TunnelKind, parse_destination};
use pudu_core::net;
use pudu_core::ssh::SshError;

use super::Pudu;
use crate::live::on_session;
use crate::terminal::{Unknown, unknown_of};

enum State {
    /// El número identifica el encendido: apagar o reencender deja sin efecto al anterior.
    Connecting(u64),
    Retrying(u64),
    On(u64, net::Running),
    /// Falta confirmar la huella de un host.
    Trust(Unknown),
}

/// Túneles encendidos, por vault y regla.
#[derive(Default)]
pub(super) struct Tunnels {
    states: HashMap<(PathBuf, Id), State>,
    attempts: u64,
    kind: TunnelKind,
    /// Túnel que se está editando en el formulario.
    editing: Option<Id>,
}

impl Tunnels {
    fn attempt(&self, key: &(PathBuf, Id)) -> Option<u64> {
        match self.states.get(key)? {
            State::Connecting(n) | State::Retrying(n) | State::On(n, _) => Some(*n),
            State::Trust(_) => None,
        }
    }

    /// Apaga los del vault `path` cuya definición ya no está en `rules`.
    pub(super) fn keep(&mut self, path: &Path, rules: &[Tunnel]) {
        self.states
            .retain(|(vault, id), _| vault != path || rules.iter().any(|t| t.id == *id));
    }
}

const KINDS: [(TunnelKind, &str); 3] = [
    (TunnelKind::Local, "Local"),
    (TunnelKind::Remote, "Remoto"),
    (TunnelKind::Dynamic, "Dinámico"),
];

fn explain(kind: TunnelKind) -> &'static str {
    match kind {
        TunnelKind::Local => {
            "Un puerto de este equipo llega al destino a través del host (ssh -L)."
        }
        TunnelKind::Remote => {
            "Un puerto en el loopback del host llega al destino a través de este equipo (ssh -R)."
        }
        TunnelKind::Dynamic => {
            "Proxy SOCKS5 en 127.0.0.1 de este equipo que sale a la red por el host (ssh -D)."
        }
    }
}

impl Pudu {
    pub(super) fn tunnel_list(&self, data: &Data, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let path = self.vaults[self.current].path.clone();
        let rows: Vec<_> = data
            .tunnels
            .iter()
            .map(|rule| {
                let id = rule.id;
                let host = data.profile(rule.host).map_or("?", |p| p.name.as_str());
                let kind = KINDS.iter().find(|(k, _)| *k == rule.kind);
                let port = |port: u16| match port {
                    0 => "auto".to_string(),
                    port => port.to_string(),
                };
                let route = |listening: u16| match rule.kind {
                    TunnelKind::Local => format!(
                        "127.0.0.1:{} → {host} → {}",
                        port(listening),
                        rule.destination
                    ),
                    TunnelKind::Remote => format!(
                        "{host}:{} → este equipo → {}",
                        port(listening),
                        rule.destination
                    ),
                    TunnelKind::Dynamic => {
                        format!("SOCKS5 127.0.0.1:{} → {host}", port(listening))
                    }
                };
                let state = self.tunnels.states.get(&(path.clone(), id));
                let (status, listening, on) = match state {
                    None => ("Apagado", rule.port, false),
                    Some(State::Connecting(_)) => ("Conectando…", rule.port, true),
                    Some(State::Retrying(_)) => ("Se cayó, reconectando…", rule.port, true),
                    Some(State::On(_, running)) if running.is_alive() => {
                        ("Encendido", running.port, true)
                    }
                    Some(State::On(..)) => ("Se cayó, reconectando…", rule.port, true),
                    Some(State::Trust(_)) => ("Huella sin confirmar", rule.port, false),
                };
                let trust = match state {
                    Some(State::Trust((host, key, fingerprint))) => {
                        let (host, key) = (host.clone(), key.clone());
                        Some(
                            div()
                                .flex()
                                .flex_col()
                                .items_start()
                                .gap_2()
                                .child(format!(
                                    "Primera conexión con {host}. Verifica la huella: {fingerprint}"
                                ))
                                .child(
                                    Button::new(("trust-tunnel", id as usize))
                                        .small()
                                        .label("Confiar y conectar")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.edit(|data| {
                                                data.known_hosts.insert(host.clone(), key.clone())
                                            });
                                            this.start_tunnel(id, cx);
                                        })),
                                ),
                        )
                    }
                    _ => None,
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(rule.name.clone()),
                            )
                            .child(div().flex_1().text_sm().text_color(muted).child(format!(
                                "{} · {status}",
                                kind.map_or("", |(_, label)| label)
                            )))
                            .child(
                                Button::new(("toggle-tunnel", id as usize))
                                    .small()
                                    .label(if on { "Apagar" } else { "Encender" })
                                    .map(|b| if on { b.outline() } else { b.primary() })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if on {
                                            let path = this.vaults[this.current].path.clone();
                                            this.tunnels.states.remove(&(path, id));
                                            cx.notify();
                                        } else {
                                            this.start_tunnel(id, cx);
                                        }
                                    })),
                            )
                            .child(
                                Button::new(("edit-tunnel", id as usize))
                                    .ghost()
                                    .small()
                                    .icon(IconName::NotebookPen)
                                    .tooltip("Editar túnel")
                                    .accessibility_label("Editar túnel")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.edit_tunnel(id, window, cx)
                                    })),
                            )
                            .child(
                                Button::new(("drop-tunnel", id as usize))
                                    .ghost()
                                    .small()
                                    .icon(IconName::Trash)
                                    .tooltip("Eliminar túnel")
                                    .accessibility_label("Eliminar túnel")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.edit(|data| data.tunnels.retain(|t| t.id != id));
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(div().text_sm().child(route(listening)))
                    .children(trust)
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_2xl().child("Túneles"))
            .when(rows.is_empty(), |d| {
                d.child(
                    div()
                        .text_color(muted)
                        .child("Aún no hay túneles. Crea uno en el panel de la derecha."),
                )
            })
            .children(rows)
    }

    pub(super) fn tunnel_form(&self, data: &Data, cx: &mut Context<Self>) -> Div {
        let i = &self.inputs;
        let editing = self.tunnels.editing.is_some();
        let chosen = self.tunnels.kind;
        let kinds = KINDS.iter().enumerate().map(|(index, (kind, label))| {
            let kind = *kind;
            Button::new(("tunnel-kind", index))
                .small()
                .label(*label)
                .map(|b| {
                    if kind == chosen {
                        b.primary()
                    } else {
                        b.outline()
                    }
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.tunnels.kind = kind;
                    cx.notify();
                }))
        });
        let hosts: Vec<_> = data
            .profiles
            .iter()
            .filter(|p| p.protocol == Protocol::Ssh)
            .map(|p| p.name.as_str())
            .collect();
        let muted = cx.theme().muted_foreground;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_2xl().child(if editing {
                "Editar túnel"
            } else {
                "Nuevo túnel"
            }))
            .child(div().flex().gap_2().children(kinds))
            .child(div().text_sm().text_color(muted).child(explain(chosen)))
            .child(Input::new(&i.tunnel_name))
            .child(Input::new(&i.tunnel_host))
            .child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(format!("Hosts SSH: {}", hosts.join(", "))),
            )
            .child(Input::new(&i.tunnel_port))
            .when(chosen != TunnelKind::Dynamic, |d| {
                d.child(Input::new(&i.tunnel_destination))
            })
            .child(
                Button::new("save-tunnel")
                    .primary()
                    .label("Guardar túnel")
                    .on_click(cx.listener(|this, _, window, cx| this.save_tunnel(window, cx))),
            )
            .when(editing, |d| {
                d.child(
                    Button::new("cancel-tunnel")
                        .ghost()
                        .label("Cancelar")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.clear_tunnel_form(window, cx)),
                        ),
                )
            })
    }

    fn clear_tunnel_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tunnels.editing = None;
        for input in [
            &self.inputs.tunnel_name,
            &self.inputs.tunnel_host,
            &self.inputs.tunnel_port,
            &self.inputs.tunnel_destination,
        ] {
            self.set(input, "", window, cx);
        }
        cx.notify();
    }

    fn edit_tunnel(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        let Some(data) = self.current_vault().map(|v| &v.data) else {
            return;
        };
        let Some(rule) = data.tunnels.iter().find(|t| t.id == id).cloned() else {
            return;
        };
        let host = data
            .profile(rule.host)
            .map_or_else(String::new, |p| p.name.clone());
        let port = match rule.port {
            0 => String::new(),
            port => port.to_string(),
        };
        self.set(&self.inputs.tunnel_name, &rule.name, window, cx);
        self.set(&self.inputs.tunnel_host, &host, window, cx);
        self.set(&self.inputs.tunnel_port, &port, window, cx);
        self.set(
            &self.inputs.tunnel_destination,
            &rule.destination,
            window,
            cx,
        );
        self.tunnels.kind = rule.kind;
        self.tunnels.editing = Some(id);
        cx.notify();
    }

    fn save_tunnel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let i = &self.inputs;
        let inputs = [
            i.tunnel_name.clone(),
            i.tunnel_host.clone(),
            i.tunnel_port.clone(),
            i.tunnel_destination.clone(),
        ];
        let [name, host, port, destination] = inputs
            .each_ref()
            .map(|input| Self::value(input, cx).trim().to_string());
        let kind = self.tunnels.kind;
        if name.is_empty() {
            return self.fail("Ponle un nombre al túnel", cx);
        }
        let port = match port.as_str() {
            "" => 0,
            text => match text.parse() {
                Ok(port) => port,
                Err(_) => return self.fail("El puerto debe ser un número", cx),
            },
        };
        let destination = if kind == TunnelKind::Dynamic {
            String::new()
        } else if parse_destination(&destination).is_some() {
            destination
        } else {
            return self.fail("El destino debe ser host:puerto", cx);
        };
        let found = self.current_vault().and_then(|v| {
            v.data
                .profiles
                .iter()
                .find(|p| p.protocol == Protocol::Ssh && p.name == host)
                .map(|p| p.id)
        });
        let Some(host) = found else {
            return self.fail(format!("No hay un host SSH llamado «{host}»"), cx);
        };
        self.message = None;
        // El que se editaba puede haber sido borrado entretanto: entonces es uno nuevo.
        let editing = self.tunnels.editing;
        let saved = self.edit(|data| {
            let found = data.tunnels.iter().position(|t| Some(t.id) == editing);
            let id = match found {
                Some(index) => data.tunnels[index].id,
                None => data.new_id(),
            };
            let tunnel = Tunnel {
                id,
                name,
                kind,
                host,
                port,
                destination,
            };
            match found {
                Some(index) => data.tunnels[index] = tunnel,
                None => data.tunnels.push(tunnel),
            }
            id
        });
        self.clear_tunnel_form(window, cx);
        // Si estaba encendido, se reenciende con lo nuevo.
        if let Some(id) = saved {
            let key = (self.vaults[self.current].path.clone(), id);
            if self.tunnels.states.remove(&key).is_some() {
                self.start_tunnel(id, cx);
            }
        }
    }

    /// Enciende y, si después se cae, reconecta hasta que se apague.
    fn start_tunnel(&mut self, id: Id, cx: &mut Context<Self>) {
        let path = self.vaults[self.current].path.clone();
        let key = (path, id);
        self.tunnels.attempts += 1;
        let attempt = self.tunnels.attempts;
        self.tunnels
            .states
            .insert(key.clone(), State::Connecting(attempt));
        cx.spawn(async move |this, cx| {
            // El puerto automático se conserva al reconectar.
            let mut port = None;
            let mut wait = 5;
            loop {
                let Ok(Some((rule, route, known))) =
                    this.update(cx, |this, cx| this.tunnel_job(&key, attempt, cx))
                else {
                    return;
                };
                let listen = port.unwrap_or(rule.port);
                let started = on_session(move || async move {
                    net::start(&route, &known, rule.kind, listen, &rule.destination).await
                })
                .await;
                let retry = this.update(cx, |this, cx| {
                    // Apagado, bloqueado o reencendido mientras conectaba: aquí se suelta.
                    if this.tunnels.attempt(&key) != Some(attempt) {
                        return false;
                    }
                    cx.notify();
                    match started {
                        Ok(running) => {
                            port = Some(running.port);
                            wait = 5;
                            this.tunnels
                                .states
                                .insert(key.clone(), State::On(attempt, running));
                            true
                        }
                        Err(error) => this.tunnel_failed(&key, attempt, port.is_some(), error),
                    }
                });
                if !matches!(retry, Ok(true)) {
                    return;
                }
                loop {
                    cx.background_executor()
                        .timer(Duration::from_secs(wait))
                        .await;
                    let alive = this.update(cx, |this, cx| match this.tunnels.states.get(&key) {
                        Some(State::On(n, running)) if *n == attempt && running.is_alive() => {
                            Some(true)
                        }
                        Some(State::On(n, _)) if *n == attempt => {
                            this.tunnels
                                .states
                                .insert(key.clone(), State::Retrying(attempt));
                            cx.notify();
                            Some(false)
                        }
                        Some(State::Retrying(n)) if *n == attempt => Some(false),
                        _ => None,
                    });
                    match alive {
                        Ok(Some(true)) => {}
                        Ok(Some(false)) => break,
                        _ => return,
                    }
                }
                wait = (wait * 2).min(60);
            }
        })
        .detach();
        cx.notify();
    }

    /// Lo necesario para conectar, o nada si el túnel ya no debe seguir.
    fn tunnel_job(
        &mut self,
        key: &(PathBuf, Id),
        attempt: u64,
        cx: &mut Context<Self>,
    ) -> Option<(
        Tunnel,
        Vec<Target>,
        std::collections::BTreeMap<String, String>,
    )> {
        if self.tunnels.attempt(key) != Some(attempt) {
            return None;
        }
        let vault = self
            .vaults
            .iter()
            .find(|v| v.path == key.0)
            .and_then(|v| v.open.as_ref())?;
        let rule = vault.data.tunnels.iter().find(|t| t.id == key.1)?.clone();
        match vault.data.route(rule.host) {
            Ok(route) => Some((rule, route, vault.data.known_hosts.clone())),
            Err(error) => {
                self.tunnels.states.remove(key);
                self.fail(error.to_string(), cx);
                None
            }
        }
    }

    /// Devuelve si hay que reintentar: solo un túnel que ya funcionó y por algo pasajero.
    fn tunnel_failed(
        &mut self,
        key: &(PathBuf, Id),
        attempt: u64,
        worked: bool,
        error: SshError,
    ) -> bool {
        if let Some(unknown) = unknown_of(&error) {
            self.tunnels
                .states
                .insert(key.clone(), State::Trust(unknown));
            return false;
        }
        // Insistir con una credencial mala puede bloquear la cuenta.
        let fatal = matches!(
            error,
            SshError::Auth(_) | SshError::NoCredential(_) | SshError::KeyChanged { .. }
        );
        if worked && !fatal {
            self.tunnels
                .states
                .insert(key.clone(), State::Retrying(attempt));
            return true;
        }
        self.tunnels.states.remove(key);
        self.message = Some(format!("Túnel: {error}"));
        false
    }
}
