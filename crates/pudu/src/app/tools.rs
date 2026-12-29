//! Panel derecho de herramientas y barra de estado.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, Textarea};
use gpui_kit::component::{ActiveTheme, Disableable, Sizable};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pudu_core::model::{Secret, Snippet, parse_destination};
use pudu_core::net;

use super::{Panel, Pudu, Tab};
use crate::brand::{ACCENTS, Appearance};
use crate::live::{Insert, Kind, Live, Source, on_session, sudo_key};

#[derive(Clone, Copy, PartialEq)]
pub enum Tool {
    Snippets,
    History,
    Notes,
    Themes,
    Ports,
    Files,
    Monitor,
    Docker,
    Processes,
}

const TOOLS: [(Tool, &str, IconName); 9] = [
    (Tool::Snippets, "Snippets", IconName::Braces),
    (Tool::History, "Historial", IconName::Clock),
    (Tool::Notes, "Notas del host", IconName::NotebookPen),
    (Tool::Themes, "Temas", IconName::Palette),
    (Tool::Ports, "Puertos", IconName::ArrowLeftRight),
    (Tool::Files, "Archivos", IconName::FolderOpen),
    (Tool::Monitor, "Monitor", IconName::Activity),
    (Tool::Docker, "Docker", IconName::Container),
    (Tool::Processes, "Procesos", IconName::Cpu),
];

impl Pudu {
    pub(super) fn active_tab(&self) -> Option<&Tab> {
        let Panel::Terminal(id) = self.panel else {
            return None;
        };
        self.tabs.iter().find(|t| t.id() == id)
    }

    /// Crea o descarta la vista viva según la herramienta y la pestaña activas.
    pub(super) fn sync_live(&mut self, cx: &mut Context<Self>) {
        let kind = match self.tool {
            Some(Tool::Monitor) => Some(Kind::Monitor),
            Some(Tool::Processes) => Some(Kind::Processes),
            Some(Tool::Docker) => Some(Kind::Docker),
            Some(Tool::Files) => Some(Kind::Files),
            Some(Tool::History) => Some(Kind::History),
            _ => None,
        };
        let wanted = kind.and_then(|kind| {
            let tab = self.active_tab()?;
            let source = match tab.terminal.as_ref()?.read(cx).remote() {
                Some(remote) => Source::Remote(remote),
                None if tab.route.is_none() => Source::Local,
                None => return None,
            };
            Some((tab.id(), kind, source))
        });
        match wanted {
            Some((id, kind, source)) => {
                if !matches!(&self.live, Some((i, k, _)) if (*i, *k) == (id, kind)) {
                    let password = self
                        .active_tab()
                        .and_then(|t| t.route.as_ref()?.last()?.secret.as_ref())
                        .and_then(|s| match s {
                            Secret::Password(password) => Some(password.clone()),
                            _ => None,
                        });
                    let sudo = self.inputs.sudo.clone();
                    let host = self
                        .active_tab()
                        .and_then(|t| Some(sudo_key(t.route.as_ref()?.last()?)))
                        .unwrap_or_default();
                    let live = cx.new(|cx| Live::new(kind, source, sudo, password, host, cx));
                    self._live_events = Some(cx.subscribe(&live, |this, _, event: &Insert, cx| {
                        let terminal = this.active_tab().and_then(|t| t.terminal.clone());
                        if let Some(terminal) = terminal {
                            terminal.update(cx, |view, cx| view.send_command(&event.0, false, cx));
                        }
                    }));
                    self.live = Some((id, kind, live));
                }
            }
            None => self.live = None,
        }
    }

    fn snippets(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let has_terminal = self.active_tab().is_some();
        let snippets = self
            .current_vault()
            .map(|v| v.data.snippets.as_slice())
            .unwrap_or_default();
        let items = snippets.iter().map(|snippet| {
            let id = snippet.id;
            let insert = snippet.command.clone();
            let run = snippet.command.clone();
            div()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(snippet.name.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .truncate()
                        .child(snippet.command.clone()),
                )
                .child(
                    div()
                        .flex()
                        .gap_1()
                        .child(
                            Button::new(("insert", id as usize))
                                .xsmall()
                                .outline()
                                .label("Insertar")
                                .disabled(!has_terminal)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.send_snippet(&insert, false, window, cx)
                                })),
                        )
                        .child(
                            Button::new(("run", id as usize))
                                .xsmall()
                                .primary()
                                .label("Ejecutar")
                                .disabled(!has_terminal)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.send_snippet(&run, true, window, cx)
                                })),
                        )
                        .child(div().flex_1())
                        .child(
                            Button::new(("drop", id as usize))
                                .xsmall()
                                .ghost()
                                .icon(IconName::Trash)
                                .tooltip("Eliminar snippet")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.edit(|data| data.snippets.retain(|s| s.id != id));
                                    cx.notify();
                                })),
                        ),
                )
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .children(items)
            .child(Input::new(&self.inputs.snippet_name))
            .child(Input::new(&self.inputs.snippet_command))
            .child(
                Button::new("add-snippet")
                    .primary()
                    .icon(IconName::Plus)
                    .label("Guardar snippet")
                    .on_click(cx.listener(|this, _, window, cx| this.add_snippet(window, cx))),
            )
    }

    fn add_snippet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = Self::value(&self.inputs.snippet_name, cx)
            .trim()
            .to_string();
        let command = Self::value(&self.inputs.snippet_command, cx)
            .trim()
            .to_string();
        if name.is_empty() || command.is_empty() {
            return self.fail("El snippet necesita nombre y comando", cx);
        }
        self.edit(|data| {
            let id = data.new_id();
            data.snippets.push(Snippet { id, name, command });
        });
        for input in [
            self.inputs.snippet_name.clone(),
            self.inputs.snippet_command.clone(),
        ] {
            self.set(&input, "", window, cx);
        }
        cx.notify();
    }

    fn send_snippet(
        &mut self,
        command: &str,
        run: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.active_tab().and_then(|t| t.terminal.clone()) else {
            return;
        };
        window.focus(&view.focus_handle(cx), cx);
        view.update(cx, |view, cx| view.send_command(command, run, cx));
    }

    fn ports(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let body = div().flex().flex_col().gap_2().p_3();
        let Some(tab) = self.active_tab().filter(|t| t.route.is_some()) else {
            return body.child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child("El reenvío de puertos necesita una sesión SSH."),
            );
        };
        let open = tab
            .forwards
            .iter()
            .enumerate()
            .map(|(index, (to, listener))| {
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .child(format!("127.0.0.1:{} → {to}", listener.port)),
                    )
                    .child(
                        Button::new(("stop", index))
                            .xsmall()
                            .ghost()
                            .icon(IconName::X)
                            .tooltip("Detener")
                            .accessibility_label("Detener")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let Panel::Terminal(id) = this.panel else {
                                    return;
                                };
                                if let Some(tab) = this.tabs.iter_mut().find(|t| t.id() == id)
                                    && index < tab.forwards.len()
                                {
                                    tab.forwards.remove(index);
                                }
                                cx.notify();
                            })),
                    )
            })
            .collect::<Vec<_>>();
        let auto = self.auto_ports(tab, cx);
        body.child(auto)
            .child(div().text_xs().text_color(muted).child(
                "Abre un puerto en este equipo (solo para ti) que llega al destino a través del \
             host. Se cierra con la pestaña.",
            ))
            .children(open)
            .child(Input::new(&self.inputs.local_port))
            .child(Input::new(&self.inputs.destination))
            .child(
                Button::new("forward")
                    .primary()
                    .label("Abrir puerto")
                    .on_click(cx.listener(|this, _, _, cx| this.add_forward(cx))),
            )
    }

    fn add_forward(&mut self, cx: &mut Context<Self>) {
        let local = Self::value(&self.inputs.local_port, cx);
        let local = match local.trim() {
            "" => 0,
            text => match text.parse::<u16>() {
                Ok(port) => port,
                Err(_) => return self.fail("El puerto local debe ser un número", cx),
            },
        };
        let to = Self::value(&self.inputs.destination, cx).trim().to_string();
        let Some((host, port)) = parse_destination(&to) else {
            return self.fail("El destino debe ser host:puerto", cx);
        };
        let Some(tab) = self.active_tab() else { return };
        let id = tab.id();
        let Some(remote) = tab.terminal.as_ref().and_then(|t| t.read(cx).remote()) else {
            return self.fail("La sesión aún no está conectada", cx);
        };
        cx.spawn(async move |this, cx| {
            let opened = on_session(move || net::forward(remote, local, host, port)).await;
            let _ = this.update(cx, |this, cx| {
                match opened {
                    // Si la pestaña se cerró, el puerto se suelta aquí mismo.
                    Ok(listener) => {
                        if let Some(tab) = this.tabs.iter_mut().find(|t| t.id() == id) {
                            tab.forwards.push((to, listener));
                        }
                    }
                    Err(error) => this.message = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn notes(&self, cx: &mut Context<Self>) -> Div {
        let body = div().flex().flex_col().gap_2().p_3();
        if self.notes_for.is_none() || self.active_tab().and_then(|t| t.profile) != self.notes_for {
            return body.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Abre la sesión de un host guardado para ver sus notas."),
            );
        }
        body.child(Textarea::new(&self.inputs.notes))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("Se guardan cifradas en el vault."),
            )
            .child(
                Button::new("save-notes")
                    .primary()
                    .label("Guardar notas")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let notes = Self::value_area(&this.inputs.notes, cx);
                        if let Some(id) = this.notes_for {
                            this.edit(|data| {
                                if let Some(profile) = data.profiles.iter_mut().find(|p| p.id == id)
                                {
                                    profile.notes = notes;
                                }
                            });
                        }
                        cx.notify();
                    })),
            )
    }

    pub(super) fn themes(&self, cx: &mut Context<Self>) -> Div {
        let current = *cx.global::<Appearance>();
        let mode =
            |label: &'static str, dark: bool, dim: bool, system: bool, cx: &mut Context<Self>| {
                Button::new(label)
                    .small()
                    .label(label)
                    .map(|b| {
                        if current.system == system
                            && (system || (current.dark, current.dim) == (dark, dim))
                        {
                            b.primary()
                        } else {
                            b.outline()
                        }
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let chosen = Appearance {
                            dark,
                            dim,
                            system,
                            ..current
                        };
                        this.set_appearance(chosen, window, cx)
                    }))
            };
        let dark = mode("Oscuro", true, false, false, cx);
        let dim = mode("Intermedio", true, true, false, cx);
        let light = mode("Claro", false, false, false, cx);
        let system = mode("Sistema", current.dark, false, true, cx);
        let swatches = ACCENTS.iter().enumerate().map(|(index, (name, color, _))| {
            div()
                .id(("accent", index))
                .flex()
                .items_center()
                .gap_2()
                .p_2()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(if current.accent == index {
                    cx.theme().primary
                } else {
                    cx.theme().border
                })
                .cursor_pointer()
                .child(div().size(px(16.)).rounded_full().bg(rgb(*color)))
                .child(div().text_sm().child(*name))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_appearance(
                        Appearance {
                            accent: index,
                            ..current
                        },
                        window,
                        cx,
                    )
                }))
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(dark)
                    .child(dim)
                    .child(light)
                    .child(system),
            )
            .child(
                div()
                    .pt_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("COLOR DE ACENTO"),
            )
            .children(swatches)
    }

    /// Herramientas de la sesión, en una barra sobre la terminal; solo la activa lleva nombre.
    pub(super) fn tool_bar(&self, cx: &mut Context<Self>) -> Div {
        let buttons = TOOLS.map(|(tool, label, icon)| {
            let selected = self.tool == Some(tool);
            Button::new(label)
                .ghost()
                .small()
                .icon(icon)
                .tooltip(label)
                .accessibility_label(label)
                .when(selected, |b| {
                    b.label(label)
                        .bg(cx.theme().secondary)
                        .text_color(cx.theme().primary)
                })
                .on_click(cx.listener(move |this, _, window, cx| this.open_tool(tool, window, cx)))
        });
        div()
            .flex()
            .justify_end()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .bg(cx.theme().sidebar)
            .border_b_1()
            .border_color(cx.theme().border)
            .children(self.split_buttons(cx))
            .child(div().flex_1())
            .children(buttons)
    }

    /// Contenido de la herramienta abierta.
    pub(super) fn tool_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tool = self.tool?;
        let title = TOOLS.iter().find(|t| t.0 == tool).map_or("", |t| t.1);
        let body = match tool {
            Tool::Snippets => self.snippets(cx).into_any_element(),
            Tool::Notes => self.notes(cx).into_any_element(),
            Tool::Themes => self.themes(cx).into_any_element(),
            Tool::Ports => self.ports(cx).into_any_element(),
            _ => match &self.live {
                Some((_, _, live)) => live.clone().into_any_element(),
                None => div()
                    .p_3()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Esperando a que la sesión conecte.")
                    .into_any_element(),
            },
        };
        let panel = div()
            .flex()
            .flex_col()
            .w(px(300.))
            .h_full()
            .overflow_hidden()
            .bg(cx.theme().sidebar)
            .border_l_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(
                div()
                    .id("tool-body")
                    .flex_1()
                    .overflow_y_scroll()
                    .child(body),
            );
        Some(panel.into_any_element())
    }

    fn open_tool(&mut self, tool: Tool, window: &mut Window, cx: &mut Context<Self>) {
        self.tool = (self.tool != Some(tool)).then_some(tool);
        self.load_notes(window, cx);
        cx.notify();
    }

    /// Carga en el editor las notas del host de la pestaña activa.
    pub(super) fn load_notes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.active_tab().and_then(|t| t.profile);
        let notes = id
            .and_then(|id| self.current_vault()?.data.profile(id))
            .map(|p| p.notes.clone());
        self.notes_for = notes.as_ref().and(id);
        let notes = notes.unwrap_or_default();
        self.inputs
            .notes
            .update(cx, |input, cx| input.set_value(notes, window, cx));
    }

    pub(super) fn status_bar(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let mut bar = div()
            .flex()
            .items_center()
            .gap_4()
            .h(px(26.))
            .px_3()
            .text_xs()
            .text_color(muted)
            .bg(cx.theme().sidebar)
            .border_t_1()
            .border_color(cx.theme().border);
        match self
            .active_tab()
            .and_then(|t| Some((t, t.terminal.as_ref()?)))
        {
            Some((tab, terminal)) => {
                let connected = terminal.read(cx).remote().is_some();
                let (kind, state, color) = match (&tab.route, connected) {
                    (None, _) => ("LOCAL", "activa", cx.theme().success),
                    (Some(_), true) => ("SSH", "conectado", cx.theme().success),
                    (Some(_), false) => ("SSH", "sin conexión", cx.theme().warning),
                };
                let endpoint = tab
                    .route
                    .as_ref()
                    .and_then(|r| r.last())
                    .map(|t| format!("{}@{}:{}", t.user, t.host, t.port));
                bar = bar
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .text_color(cx.theme().primary)
                            .child(kind),
                    )
                    .child(div().text_color(color).child(format!("● {state}")))
                    .children(endpoint)
                    .child(div().flex_1())
                    .children(self.session_status(tab, connected, cx));
            }
            None => {
                let name = self
                    .current_vault()
                    .map_or_else(|| "bloqueado".to_string(), |v| v.data.name.clone());
                bar = bar
                    .child(format!("Vault: {name}"))
                    .child(div().flex_1())
                    .child("Sin telemetría");
            }
        }
        bar
    }
}
