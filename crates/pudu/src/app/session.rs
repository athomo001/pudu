//! Datos vivos de la sesión activa: barra de estado y puertos del host reenviados solos.

use std::collections::BTreeMap;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pudu_core::monitor::{self, Sample};
use pudu_core::net;
use pudu_core::ssh::{Remote, SshError};

use super::{Pudu, Tab};
use crate::live::{bytes, on_session};

const EVERY: Duration = Duration::from_secs(3);

#[derive(Default)]
pub(super) struct Stats {
    windows: Option<bool>,
    /// Ya se avisó de que no se pudo leer el host.
    warned: bool,
    /// Sin métricas que leer: no se le vuelve a preguntar nada.
    unsupported: bool,
    failures: u8,
    last: Option<(std::time::Instant, Sample)>,
    cpu: f32,
    received: f32,
    sent: f32,
    /// Puerto del host -> reenvío abierto, o `None` si el usuario lo detuvo.
    auto: BTreeMap<u16, Option<net::Listener>>,
}

impl Stats {
    fn forwarded(&self) -> usize {
        self.auto.values().flatten().count()
    }

    fn take(&mut self, now: Sample) {
        let at = std::time::Instant::now();
        if let Some((before_at, before)) = &self.last {
            let total = now.cpu_total.saturating_sub(before.cpu_total).max(1);
            self.cpu = 100. * now.cpu_busy.saturating_sub(before.cpu_busy) as f32 / total as f32;
            let seconds = at.duration_since(*before_at).as_secs_f32().max(0.1);
            self.received = now.received.saturating_sub(before.received) as f32 / seconds;
            self.sent = now.sent.saturating_sub(before.sent) as f32 / seconds;
        }
        self.last = Some((at, now));
    }
}

/// Abre los puertos nuevos con el mismo número, u otro libre si aquí está ocupado.
async fn open_ports(remote: Remote, ports: Vec<u16>) -> Vec<(u16, net::Listener)> {
    let mut opened = Vec::new();
    for port in ports {
        let same = net::forward(remote.clone(), port, "localhost".into(), port).await;
        let listener = match same {
            Ok(listener) => Ok(listener),
            Err(_) => net::forward(remote.clone(), 0, "localhost".into(), port).await,
        };
        opened.extend(listener.ok().map(|l| (port, l)));
    }
    opened
}

impl Pudu {
    /// Un reloj para el tiempo de sesión y un muestreo de la pestaña visible.
    pub(super) fn watch_session(cx: &mut Context<Self>) -> [Task<()>; 2] {
        let clock = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let updated = this.update(cx, |this, cx| {
                    this.save_workspace();
                    if this.active_tab().is_some() {
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        let sampler = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(EVERY).await;
                let Ok(job) = this.update(cx, |this, cx| this.next_sample(cx)) else {
                    break;
                };
                let Some((id, remote, windows)) = job else {
                    continue;
                };
                let session = remote.clone();
                let sampled = on_session(move || async move {
                    // Un equipo de red se reconoce sin enviarle órdenes.
                    if let Some(os) = monitor::device_by_banner(&session.banner().await) {
                        return Ok((false, Err(os)));
                    }
                    let windows = match windows {
                        Some(known) => known,
                        None => monitor::is_windows(&session).await,
                    };
                    match monitor::sample(&session, windows).await {
                        Ok(sample) => Ok((windows, Ok(sample))),
                        // Sin métricas, al menos se averigua qué es.
                        Err(error) => match match monitor::other_system(&session).await {
                            Some(os) => Some(os),
                            None => monitor::network_device(&session).await,
                        } {
                            Some(os) => Ok((windows, Err(os))),
                            None => Err(error),
                        },
                    }
                })
                .await;
                let (windows, sample) = match sampled {
                    Ok((windows, Ok(sample))) => (windows, sample),
                    Ok((_, Err(os))) => {
                        let told =
                            this.update(cx, |this, cx| this.known_without_metrics(id, os, cx));
                        if told.is_err() {
                            break;
                        }
                        continue;
                    }
                    Err(error) => {
                        let told = this.update(cx, |this, cx| this.sample_failed(id, error, cx));
                        if told.is_err() {
                            break;
                        }
                        continue;
                    }
                };
                let Ok(new) = this.update(cx, |this, cx| {
                    let auto = this.auto_ports;
                    let Some(tab) = this.tabs.iter_mut().find(|t| t.id() == id) else {
                        return Vec::new();
                    };
                    let profile = tab.profile.filter(|_| !sample.os.is_empty());
                    let vault = tab.vault.clone();
                    let os = sample.os.clone();
                    this.remember_os(&vault, profile, os);
                    let Some(tab) = this.tabs.iter_mut().find(|t| t.id() == id) else {
                        return Vec::new();
                    };
                    let stats = &mut tab.stats;
                    stats.windows = Some(windows);
                    // Lo que dejó de escuchar se cierra; lo detenido a mano se recuerda.
                    stats.auto.retain(|port, _| sample.ports.contains(port));
                    let new: Vec<u16> = sample
                        .ports
                        .iter()
                        .copied()
                        .filter(|p| auto && !stats.auto.contains_key(p))
                        .collect();
                    stats.take(sample);
                    cx.notify();
                    new
                }) else {
                    break;
                };
                if new.is_empty() {
                    continue;
                }
                let opened = on_session(move || async move { Ok(open_ports(remote, new).await) });
                let Ok(opened) = opened.await else {
                    continue;
                };
                let updated = this.update(cx, |this, cx| {
                    let auto = this.auto_ports;
                    if let Some(tab) = this.tabs.iter_mut().find(|t| t.id() == id) {
                        for (port, listener) in opened {
                            // Desactivado mientras se abrían: se sueltan aquí.
                            if auto {
                                tab.stats.auto.insert(port, Some(listener));
                            }
                        }
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        [clock, sampler]
    }

    /// La pestaña visible o, si no hay, una conectada que aún no se ha leído: así el sistema
    /// del host se detecta aunque se vuelva a la lista enseguida.
    fn next_sample(&self, cx: &App) -> Option<(EntityId, Remote, Option<bool>)> {
        let job = |tab: &Tab| {
            tab.route.as_ref().filter(|_| !tab.stats.unsupported)?;
            let remote = tab.terminal.as_ref()?.read(cx).remote()?;
            Some((tab.id(), remote, tab.stats.windows))
        };
        self.active_tab().and_then(job).or_else(|| {
            self.tabs
                .iter()
                .filter(|t| t.stats.last.is_none() && !t.stats.warned)
                .find_map(job)
        })
    }

    fn known_without_metrics(&mut self, id: EntityId, os: &str, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id() == id) else {
            return;
        };
        // No hay nada que volver a pedir en segundo plano.
        (tab.stats.warned, tab.stats.unsupported) = (true, true);
        let (vault, profile) = (tab.vault.clone(), tab.profile);
        self.remember_os(&vault, profile, os.to_string());
        cx.notify();
    }

    /// Si nunca se pudo leer, se insiste poco: avisa una vez, deja el icono genérico y para.
    fn sample_failed(&mut self, id: EntityId, error: SshError, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id() == id) else {
            return;
        };
        // Un fallo suelto deja la barra con lo último.
        if tab.stats.last.is_some() {
            return;
        }
        tab.stats.failures += 1;
        if tab.stats.failures == 1 {
            tab.stats.warned = true;
            return self.fail(format!("No se pudo leer el estado del host: {error}"), cx);
        }
        if tab.stats.failures < 3 {
            return;
        }
        tab.stats.unsupported = true;
        let (vault, profile) = (tab.vault.clone(), tab.profile);
        // Un sistema ya reconocido no se pierde por una mala conexión.
        let unknown = profile
            .and_then(|id| self.current_vault()?.data.profile(id))
            .is_some_and(|p| p.os.is_empty());
        if unknown {
            self.remember_os(&vault, profile, "generic".into());
        }
    }

    /// Parte derecha de la barra de estado.
    pub(super) fn session_status(
        &self,
        tab: &Tab,
        connected: bool,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        let seconds = tab.opened.elapsed().as_secs();
        let mut items = vec![div().child(format!(
            "{:02}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        ))];
        let stats = &tab.stats;
        if let Some((_, sample)) = stats.last.as_ref().filter(|_| connected) {
            let cpu = div().child(format!("CPU {:.0} %", stats.cpu));
            items.push(cpu.when(stats.cpu >= 80., |d| d.text_color(cx.theme().warning)));
            items.push(div().child(format!(
                "RAM {} / {}",
                bytes(sample.mem_used),
                bytes(sample.mem_total)
            )));
            items.push(div().child(format!(
                "↓ {}/s  ↑ {}/s",
                bytes(stats.received as u64),
                bytes(stats.sent as u64)
            )));
        }
        let ports = stats.forwarded() + tab.forwards.len();
        if ports > 0 {
            items.push(div().child(format!("⇆ {ports}")));
        }
        items
    }

    /// Lista de puertos detectados, encima del reenvío manual.
    pub(super) fn auto_ports(&self, tab: &Tab, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let enabled = self.auto_ports;
        let id = tab.id();
        let header = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .text_sm()
                    .child(format!("{} activos", tab.stats.forwarded())),
            )
            .child(
                Button::new("auto-ports")
                    .xsmall()
                    .map(|b| if enabled { b.primary() } else { b.outline() })
                    .label(if enabled {
                        "Automático: sí"
                    } else {
                        "Automático: no"
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_auto_ports(cx))),
            );
        let rows = tab.stats.auto.iter().map(|(&port, listener)| {
            let local = listener.as_ref().map(|l| l.port);
            let action = |name: &'static str, icon: IconName, label: &'static str| {
                Button::new((name, usize::from(port)))
                    .xsmall()
                    .ghost()
                    .icon(icon)
                    .tooltip(label)
                    .accessibility_label(label)
            };
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .size(px(8.))
                        .flex_none()
                        .rounded_full()
                        .bg(rgb(if local.is_some() { 0x16a34a } else { 0x64748b })),
                )
                .child(
                    div()
                        .flex_1()
                        .overflow_hidden()
                        .child(div().text_sm().child(format!("Puerto {port}")))
                        .child(div().truncate().text_xs().text_color(muted).child(
                            local.map_or_else(
                                || "Detenido".to_string(),
                                |local| format!("127.0.0.1:{local} → localhost:{port}"),
                            ),
                        )),
                )
                .map(|row| match local {
                    Some(local) => row
                        .child(
                            action("copy-port", IconName::Copy, "Copiar dirección").on_click(
                                cx.listener(move |_, _, _, cx| {
                                    let address = format!("127.0.0.1:{local}");
                                    cx.write_to_clipboard(ClipboardItem::new_string(address));
                                }),
                            ),
                        )
                        .child(
                            action("open-port", IconName::Globe, "Abrir en el navegador").on_click(
                                cx.listener(move |_, _, _, cx| {
                                    cx.open_url(&format!("http://127.0.0.1:{local}"))
                                }),
                            ),
                        )
                        .child(action("stop-port", IconName::Square, "Detener").on_click(
                            cx.listener(move |this, _, _, cx| {
                                if let Some(tab) = this.tabs.iter_mut().find(|t| t.id() == id) {
                                    tab.stats.auto.insert(port, None);
                                }
                                cx.notify();
                            }),
                        )),
                    // Sin la entrada, el próximo muestreo lo vuelve a abrir.
                    None => row.child(action("start-port", IconName::Play, "Reenviar").on_click(
                        cx.listener(move |this, _, _, cx| {
                            if let Some(tab) = this.tabs.iter_mut().find(|t| t.id() == id) {
                                tab.stats.auto.remove(&port);
                            }
                            cx.notify();
                        }),
                    )),
                })
        });
        div().flex().flex_col().gap_2().child(header).children(rows)
    }

    fn toggle_auto_ports(&mut self, cx: &mut Context<Self>) {
        self.auto_ports = !self.auto_ports;
        if !self.auto_ports {
            for tab in &mut self.tabs {
                tab.stats.auto.clear();
            }
        }
        if let Some(dir) = &self.dir {
            let flag = dir.join("auto-ports-off");
            let saved = if self.auto_ports {
                std::fs::remove_file(flag)
            } else {
                std::fs::write(flag, "")
            };
            if let Err(error) = saved
                && error.kind() != std::io::ErrorKind::NotFound
            {
                self.message = Some(format!("No se guardó el ajuste de puertos: {error}"));
            }
        }
        cx.notify();
    }
}
