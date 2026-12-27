//! Aviso y descarga de versiones nuevas.

use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Disableable, Sizable};
use gpui_kit::*;
use pudu_core::update::{self, Kind, Next, Ready};

use super::Pudu;
use crate::terminal::RUNTIME;

#[derive(Default)]
pub(super) struct Update {
    ready: Option<Ready>,
    /// Se pulsó «Después»: el aviso no vuelve hasta que salga otra versión.
    postponed: bool,
    checking: bool,
    /// Resultado de la última búsqueda, para Ajustes.
    status: Option<String>,
    _timer: Option<Task<()>>,
}

impl Pudu {
    /// Busca al arrancar y cada 6 horas, salvo que se apague en Ajustes.
    pub(super) fn watch_updates(&mut self, cx: &mut Context<Self>) {
        update::clean_up();
        self.update._timer = Some(cx.spawn(async move |this, cx| {
            loop {
                let alive = this.update(cx, |this, cx| {
                    if this
                        .dir
                        .as_ref()
                        .is_some_and(|d| !d.join("update-off").exists())
                    {
                        this.check_update(cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_secs(6 * 3600))
                    .await;
            }
        }));
    }

    fn check_update(&mut self, cx: &mut Context<Self>) {
        if self.update.checking {
            return;
        }
        let (Some(dir), Some(kind), Ok(runtime)) = (&self.dir, Kind::current(), RUNTIME.as_ref())
        else {
            self.update.status = Some("No hay actualizaciones automáticas en este equipo.".into());
            cx.notify();
            return;
        };
        let folder = dir.join("updates");
        let task = runtime.spawn(update::check(folder, env!("CARGO_PKG_VERSION"), kind));
        self.update.checking = true;
        self.update.status = Some("Buscando…".into());
        cx.spawn(async move |this, cx| {
            let found = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                let state = &mut this.update;
                state.checking = false;
                state.status = match found {
                    Ok(Some(ready)) => {
                        if state.ready.as_ref().map(|r| &r.version) != Some(&ready.version) {
                            state.postponed = false;
                        }
                        let text = format!("Versión {} descargada.", ready.version);
                        state.ready = Some(ready);
                        Some(text)
                    }
                    Ok(None) => Some("Ya tienes la última versión.".into()),
                    Err(error) => Some(format!("No se pudo buscar: {error}")),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn install_update(&mut self, cx: &mut Context<Self>) {
        let Some(ready) = &self.update.ready else {
            return;
        };
        match ready.install() {
            Ok(Next::Quit) => cx.quit(),
            Ok(Next::Reopen) => {
                self.update.postponed = true;
                self.update.status = Some(format!(
                    "Termina la instalación y vuelve a abrir Pudu. Archivo: {}",
                    ready.path.display()
                ));
                cx.notify();
            }
            Err(error) => self.fail(format!("No se pudo actualizar: {error}"), cx),
        }
    }

    fn install_button(&self, cx: &mut Context<Self>) -> Button {
        Button::new("update-install")
            .primary()
            .small()
            .label("Instalar ahora")
            .on_click(cx.listener(|this, _, _, cx| this.install_update(cx)))
    }

    pub(super) fn update_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let ready = self
            .update
            .ready
            .as_ref()
            .filter(|_| !self.update.postponed)?;
        Some(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .bg(cx.theme().sidebar)
                .border_b_1()
                .border_color(cx.theme().border)
                .child(div().flex_1().child(format!(
                    "Pudu {} está lista. Instalarla cierra las sesiones abiertas.",
                    ready.version
                )))
                .child(self.install_button(cx))
                .child(
                    Button::new("update-later")
                        .ghost()
                        .small()
                        .label("Después")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.update.postponed = true;
                            cx.notify();
                        })),
                ),
        )
    }

    /// Sección de Ajustes.
    pub(super) fn update_settings(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().pt_3().text_2xl().child("Actualizaciones"))
            .child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(format!("Tienes la versión {}.", env!("CARGO_PKG_VERSION"))),
            )
            .child(self.switch("update-off", "Buscar y descargar solo", cx))
            .child(
                Button::new("update-check")
                    .outline()
                    .label("Buscar ahora")
                    .disabled(self.update.checking)
                    .on_click(cx.listener(|this, _, _, cx| this.check_update(cx))),
            )
            .children(
                self.update
                    .status
                    .clone()
                    .map(|s| div().text_sm().text_color(muted).child(s)),
            )
            .children(self.update.ready.as_ref().map(|_| self.install_button(cx)))
    }
}
