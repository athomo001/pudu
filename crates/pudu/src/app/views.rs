//! Pantallas de la ventana principal.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme, Disableable, Icon, Sizable, TitleBar};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pudu_core::import::Preview;
use pudu_core::model::{Data, Env, Id, Profile, Protocol, group_key};

use super::workspace;
use super::{Panel, Pudu};
use crate::brand::pudu;
use crate::remote_desktop::DesktopView;
use crate::terminal::TerminalView;

/// Host que se arrastra hacia un grupo: se ve su ficha entera bajo el puntero.
#[derive(Clone)]
struct DraggedHost {
    id: Id,
    kind: &'static str,
    name: SharedString,
    endpoint: SharedString,
    color: Rgba,
}

impl Render for DraggedHost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let line = |text: SharedString| div().w_full().truncate().text_center().child(text);
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap_1()
            .w(px(168.))
            .px_3()
            .py_2()
            .rounded(px(18.))
            .border_2()
            .border_color(cx.theme().primary)
            .bg(cx.theme().popover)
            .text_color(cx.theme().foreground)
            .shadow_lg()
            .opacity(0.92)
            .child(div().w_full().text_xs().text_color(muted).child(self.kind))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(44.))
                    .rounded_full()
                    .bg(self.color)
                    .text_color(rgb(0xffffff))
                    .text_lg()
                    .font_weight(FontWeight::BOLD)
                    .child(self.name.chars().take(2).collect::<String>().to_uppercase()),
            )
            .child(line(self.name.clone()).font_weight(FontWeight::SEMIBOLD))
            .child(line(self.endpoint.clone()).text_xs().text_color(muted))
    }
}

/// Hace que soltar un host sobre `target` lo mueva al grupo `name`.
fn drop_into(target: Div, name: String, cx: &mut Context<Pudu>) -> Div {
    let accent = cx.theme().primary;
    target
        .rounded(px(18.))
        .drag_over::<DraggedHost>(move |style, _, _, _| style.bg(accent.opacity(0.3)).shadow_lg())
        .on_drop(cx.listener(move |this, host: &DraggedHost, _, cx| {
            let id = host.id;
            let Some(data) = this.current_vault().map(|v| &v.data) else {
                return;
            };
            let group = data.group_named(&name).map(|g| g.id);
            // Soltarlo en su propio grupo no hace nada.
            if group.is_none() || data.profile(id).is_none_or(|p| p.group == group) {
                return;
            }
            this.edit(|data| {
                if let Some(p) = data.profiles.iter_mut().find(|p| p.id == id) {
                    p.group = group;
                }
            });
            this.celebrate(id, cx);
        }))
}

/// Fondos de avatar; todos admiten texto blanco encima.
const TINTS: [u32; 6] = [0xa4551f, 0x2f6f5e, 0x35618f, 0x7a4b8c, 0x8f3b4a, 0x6b6426];

fn tint(text: &str) -> Rgba {
    let sum: usize = text.bytes().map(usize::from).sum();
    rgb(TINTS[sum % TINTS.len()])
}

fn title(text: impl Into<SharedString>) -> Div {
    div()
        .text_2xl()
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}

/// Tarjeta centrada para bloqueo, alta y formularios.
fn sheet(cx: &App) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .w(px(440.))
        .p_8()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().popover)
        .shadow_lg()
}

/// Color del entorno; el texto va siempre al lado.
pub(super) fn env_color(env: Env) -> Rgba {
    rgb(match env {
        Env::Production => 0xef4444,
        Env::Testing => 0xd97706,
        Env::Development => 0x16a34a,
        Env::None => 0x64748b,
    })
}

fn env_picker(
    id: &'static str,
    current: Env,
    pick: fn(&mut Pudu, Env),
    cx: &mut Context<Pudu>,
) -> Div {
    div()
        .flex()
        .flex_wrap()
        .gap_1()
        .children(Env::ALL.map(|env| {
            Button::new((id, env as usize))
                .small()
                .label(env.label())
                .map(|b| {
                    if env == current {
                        b.primary()
                    } else {
                        b.outline()
                    }
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    pick(this, env);
                    cx.notify();
                }))
        }))
}

/// Sección de formulario dentro del panel lateral.
fn form() -> Div {
    div().flex().flex_col().gap_3().w_full()
}

fn hint(text: &'static str, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text)
}

fn heading(text: &'static str, subtitle: &'static str, cx: &App) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap_2()
        .pb_2()
        .child(pudu(5.))
        .child(title(text))
        .child(hint(subtitle, cx))
}

impl Pudu {
    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // Primero: los demás elementos dejan `cx` prestado.
        let sponsor = self
            .sponsor_button(cx)
            .filter(|_| self.current_vault().is_some());
        let muted = cx.theme().muted_foreground;
        let vaults = self.vaults.iter().enumerate().map(|(index, slot)| {
            let name = slot.open.as_ref().map(|v| v.data.name.clone());
            let selected = index == self.current;
            Button::new(("vault", index))
                .small()
                .map(|b| match &name {
                    Some(name) => b.label(name.clone()),
                    None => b.icon(IconName::Lock).label("Bloqueado"),
                })
                .map(|b| if selected { b.primary() } else { b.outline() })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.current = index;
                    this.panel = Panel::Hosts;
                    this.deleting = None;
                    cx.notify();
                }))
        });
        let open = self.current_vault().is_some();
        let item = |id: &'static str, label: &'static str, icon: IconName, active: bool| {
            Button::new(id)
                .ghost()
                .w_full()
                .accessibility_label(label)
                // El contenido propio a lo ancho alinea a la izquierda.
                .child(
                    div()
                        .flex()
                        .w_full()
                        .items_center()
                        .gap_2()
                        .child(Icon::new(icon))
                        .child(label),
                )
                .when(active, |b| b.bg(cx.theme().secondary))
        };
        let nav = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                item(
                    "nav-hosts",
                    "Hosts",
                    IconName::Server,
                    matches!(self.panel, Panel::Hosts),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.panel = Panel::Hosts;
                    cx.notify();
                })),
            )
            .child(
                item(
                    "nav-new",
                    "Nuevo host",
                    IconName::Plus,
                    matches!(self.panel, Panel::AddHost),
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    if !this.keep_form {
                        this.reset_host_form(window, cx);
                    }
                    this.panel = Panel::AddHost;
                    cx.notify();
                })),
            )
            .child(
                item(
                    "nav-manage",
                    "Identidades y grupos",
                    IconName::Users,
                    matches!(self.panel, Panel::Manage),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.panel = Panel::Manage;
                    cx.notify();
                })),
            )
            .child(
                item(
                    "nav-tunnels",
                    "Túneles",
                    IconName::ArrowLeftRight,
                    matches!(self.panel, Panel::Tunnels),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.panel = Panel::Tunnels;
                    cx.notify();
                })),
            )
            .child(
                item(
                    "nav-settings",
                    "Ajustes y respaldo",
                    IconName::Settings,
                    matches!(self.panel, Panel::Settings),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.panel = Panel::Settings;
                    cx.notify();
                })),
            )
            .child(
                item("nav-files", "Archivos", IconName::FolderOpen, false)
                    .on_click(cx.listener(|this, _, window, cx| this.open_transfer(window, cx))),
            )
            .child(
                item("nav-local", "Terminal local", IconName::Terminal, false).on_click(
                    cx.listener(|this, _, window, cx| this.open_terminal(None, None, window, cx)),
                ),
            )
            .child(
                div()
                    .pt_3()
                    .px_2()
                    .text_xs()
                    .text_color(muted)
                    .child("Importar"),
            )
            .child(
                item("nav-file", "Archivo JSON o CSV", IconName::Upload, false)
                    .on_click(cx.listener(|this, _, _, cx| this.import_file(cx))),
            )
            .child(
                item("nav-ssh", "~/.ssh/config", IconName::Download, false)
                    .on_click(cx.listener(|this, _, _, cx| this.preview_import(cx))),
            );
        let can_lock = self.vaults.iter().any(|v| v.password && v.open.is_some());
        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_2()
            .w(px(210.))
            .h_full()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .children(vaults)
                    .child(
                        Button::new("add-vault")
                            .ghost()
                            .small()
                            .icon(IconName::Plus)
                            .tooltip("Agregar vault")
                            .accessibility_label("Agregar vault")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.panel = Panel::NewVault;
                                this.set(&this.inputs.name.clone(), "", window, cx);
                                this.clear_secrets(window, cx);
                                cx.notify();
                            })),
                    ),
            )
            .when(open, |d| d.child(nav))
            .child(div().flex_1())
            .children(sponsor)
            .when(open, |d| {
                d.child(
                    item(
                        "nav-theme",
                        "Apariencia",
                        IconName::Palette,
                        matches!(self.panel, Panel::Themes),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.panel = Panel::Themes;
                        cx.notify();
                    })),
                )
            })
            .child(
                item("lock", "Bloquear", IconName::Lock, false)
                    .disabled(!can_lock)
                    .on_click(cx.listener(|this, _, window, cx| this.lock(window, cx))),
            )
    }

    /// Crece con cada token fallido y desaparece para siempre con uno válido.
    fn sponsor_button(&self, cx: &mut Context<Self>) -> Option<Button> {
        let sponsor = self.sponsor.as_ref().filter(|s| !s.unlocked)?;
        // Rosa de patrocinio, fijo en todos los temas para que destaque; admite texto blanco.
        let style = ButtonCustomVariant::new(cx)
            .color(rgb(0xdb2777).into())
            .hover(rgb(0xbe185d).into())
            .active(rgb(0x9d174d).into())
            .foreground(white())
            .shadow(true);
        let button = Button::new("nav-sponsor")
            .custom(style)
            // En reposo la variante propia solo tiñe al 20 %.
            .bg(rgb(0xdb2777))
            .w_full()
            .h(px(44. + 10. * sponsor.scale() as f32))
            .font_weight(FontWeight::BOLD)
            .icon(IconName::Heart)
            .label("Patrocinar")
            .on_click(cx.listener(|this, _, _, cx| {
                this.panel = Panel::Sponsor;
                cx.notify();
            }));
        Some(button)
    }

    fn sponsor_panel(&self, cx: &mut Context<Self>) -> Div {
        let id = self
            .sponsor
            .as_ref()
            .map(|s| s.instance_id.clone())
            .unwrap_or_default();
        form()
            .child(title("Patrocinar"))
            .child(hint(
                "Pudu funciona completo sin pagar. Si patrocinas, envía este identificador y recibirás un token que quita el botón.",
                cx,
            ))
            .child(
                Button::new("sponsor-github")
                    .primary()
                    .icon(IconName::Heart)
                    .label("Patrocinar en GitHub")
                    .on_click(|_, _, cx| cx.open_url("https://github.com/sponsors/athomo001")),
            )
            .child(div().text_xs().child(id.clone()))
            .child(
                Button::new("sponsor-copy")
                    .outline()
                    .icon(IconName::Copy)
                    .label("Copiar identificador")
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(id.clone()))
                    }),
            )
            .child(Input::new(&self.inputs.token))
            .child(
                Button::new("sponsor-unlock")
                    .outline()
                    .label("Quitar el botón")
                    .on_click(cx.listener(|this, _, window, cx| this.unlock_sponsor(window, cx))),
            )
    }

    fn title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let path = self.vaults.get(self.current).map(|v| v.path.clone());
        let active = match self.panel {
            Panel::Terminal(id) => Some(id),
            _ => None,
        };
        let tabs = self
            .tabs
            .iter()
            .filter(|t| Some(&t.vault) == path.as_ref())
            .map(|tab| {
                let id = tab.id();
                // El nombre de la conexión, no el título que anuncia la shell remota.
                let label = tab.title.clone();
                let desktop = tab.view.clone().downcast::<DesktopView>().ok();
                let protocol = desktop
                    .as_ref()
                    .map(|view| view.read(cx).protocol())
                    .or_else(|| tab.route.as_ref().map(|_| Protocol::Ssh))
                    .or_else(|| {
                        let data = &self.current_vault()?.data;
                        Some(data.profile(tab.profile?)?.protocol)
                    });
                let kind = protocol.map(|protocol| match protocol {
                    Protocol::Ssh => "SSH",
                    Protocol::Rdp => "RDP",
                    Protocol::Vnc => "VNC",
                    Protocol::Ftp => "FTP",
                    Protocol::WebDav => "WebDAV",
                    Protocol::Database => "BD",
                    Protocol::Web => "Web",
                });
                let muted = cx.theme().muted_foreground;
                let icon = tab.icon;
                let online = match &tab.terminal {
                    Some(terminal) => terminal.read(cx).online(),
                    None => desktop.as_ref().and_then(|view| view.read(cx).online()),
                };
                let (success, danger) = (cx.theme().success, cx.theme().danger);
                let preview = match &tab.terminal {
                    Some(terminal) => Some(Thumbnail::Terminal(terminal.clone())),
                    None => desktop.map(Thumbnail::Desktop),
                };
                div()
                    .id(("tab-preview", id))
                    .flex_none()
                    .when_some(preview, |d, preview| {
                        d.tooltip(move |_, cx| {
                            let preview = preview.clone();
                            cx.new(|_| preview).into()
                        })
                    })
                    .flex()
                    .items_center()
                    .rounded(cx.theme().radius)
                    .when(active == Some(id), |d| d.bg(cx.theme().secondary))
                    .child(
                        Button::new(("tab", id))
                            .ghost()
                            .small()
                            .icon(icon)
                            .label(match tab.env {
                                Env::None => label,
                                env => format!("{label} · {}", env.label()).into(),
                            })
                            .when_some(kind, |b, kind| {
                                b.child(div().text_xs().text_color(muted).child(kind))
                            })
                            .when_some(online, |b, up| {
                                let (text, color) = if up {
                                    ("● online", success)
                                } else {
                                    ("● offline", danger)
                                };
                                b.child(div().text_xs().text_color(color).child(text))
                            })
                            .when(tab.env != Env::None, |b| b.text_color(env_color(tab.env)))
                            .when(active == Some(id) && tab.env == Env::None, |b| {
                                b.text_color(cx.theme().primary)
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if this.tab_dragged {
                                    return;
                                }
                                if let Some(tab) = this.tabs.iter().find(|t| t.id() == id) {
                                    window.focus(&tab.focus, cx);
                                    this.panel = Panel::Terminal(id);
                                    this.load_notes(window, cx);
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        Button::new(("close", id))
                            .ghost()
                            .small()
                            .icon(IconName::X)
                            .tooltip("Cerrar pestaña")
                            .accessibility_label("Cerrar pestaña")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.tab_dragged {
                                    return;
                                }
                                this.tabs.retain(|t| t.id() != id);
                                if matches!(this.panel, Panel::Terminal(open) if open == id) {
                                    this.panel = Panel::Hosts;
                                }
                                cx.notify();
                            })),
                    )
            });
        let hosts_active = !matches!(self.panel, Panel::Terminal(_));
        let open = self.current_vault().is_some();
        // `occlude` evita que un clic en las pestañas arrastre la ventana.
        let strip = div()
            .flex()
            .items_center()
            .gap_1()
            .min_w_0()
            .occlude()
            .child(
                Button::new("hosts")
                    .ghost()
                    .small()
                    .icon(IconName::LayoutGrid)
                    .label("Hosts")
                    .when(hosts_active, |b| b.bg(cx.theme().secondary))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.panel = Panel::Hosts;
                        cx.notify();
                    })),
            )
            .child(
                // Las pestañas que no caben se recorren con la rueda o arrastrando.
                div()
                    .id("tabs")
                    .flex()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .overflow_x_scroll()
                    .track_scroll(&self.tab_scroll)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, _| {
                            // Que arrastrar entre dos pestañas no mueva la ventana.
                            window.prevent_default();
                            this.tab_grab = (event.position.x, this.tab_scroll.offset().x);
                            this.tab_dragged = false;
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                        if event.pressed_button != Some(MouseButton::Left) {
                            return;
                        }
                        let (from, offset) = this.tab_grab;
                        let moved = event.position.x - from;
                        // Un clic con el pulso flojo no es un arrastre.
                        if this.tab_dragged || moved.abs() > px(5.) {
                            this.tab_dragged = true;
                            this.tab_scroll.set_offset(point(offset + moved, px(0.)));
                            cx.notify();
                        }
                    }))
                    .children(tabs),
            )
            .child(
                Button::new("local")
                    .ghost()
                    .small()
                    .icon(IconName::Plus)
                    .tooltip("Nueva terminal local")
                    .accessibility_label("Nueva terminal local")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_terminal(None, None, window, cx)
                    })),
            );
        // Fuera del flujo: si no, muchas pestañas ensanchan la barra y empujan
        // fuera de la ventana sus botones.
        let content = div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .gap_3()
            .pr_2()
            .overflow_hidden()
            .child(div().flex_none().child(pudu(1.5)))
            .when(open, |d| d.child(strip));
        TitleBar::new().child(div().flex_1().h_full().relative().child(content))
    }

    /// Ficha vertical: caben muchas y se distinguen por sus iniciales.
    fn tile(&self, data: &Data, profile: &Profile, cx: &mut Context<Self>) -> impl IntoElement {
        let id = profile.id;
        let endpoint = match profile.protocol {
            Protocol::Ssh => format!(
                "{}{}",
                profile
                    .user
                    .as_ref()
                    .map_or(String::new(), |u| format!("{u}@")),
                profile.host
            ),
            _ => profile.host.clone(),
        };
        let confirming = self.deleting == Some(id);
        let accent = cx.theme().primary;
        let muted = cx.theme().muted_foreground;
        let env = data.env_of(profile);
        let favorite = profile.favorite;
        let star = if favorite {
            "Quitar de favoritos"
        } else {
            "Marcar como favorito"
        };
        let initials: String = profile.name.chars().take(2).collect();
        let distro = workspace::distro(&profile.os);
        let kind = match profile.protocol {
            Protocol::Ssh => "SSH",
            Protocol::Web => "WEB",
            Protocol::Ftp if profile.host.starts_with("ftp://") => "FTP sin cifrar",
            Protocol::Ftp => "FTPS",
            Protocol::WebDav => "WEBDAV",
            Protocol::Database => "BD",
            Protocol::Vnc => "VNC",
            Protocol::Rdp => "RDP",
        };
        let icon_button = |name: &'static str, icon: IconName, label: &'static str| {
            Button::new((name, id as usize))
                .ghost()
                .xsmall()
                .icon(icon)
                .tooltip(label)
                .accessibility_label(label)
        };
        let dragged = DraggedHost {
            id,
            kind,
            name: profile.name.clone().into(),
            endpoint: endpoint.clone().into(),
            color: distro.map_or_else(|| tint(&profile.name), |d| rgb(d.2)),
        };
        div()
            .id(("tile", id as usize))
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .flex()
            .flex_col()
            .items_center()
            .gap_0p5()
            .w(px(168.))
            .px_3()
            .py_2()
            .rounded(px(18.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .hover(|d| d.border_color(accent).shadow_md())
            .child(
                div()
                    .flex()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .child(div().text_xs().text_color(muted).child(kind))
                    .child(
                        icon_button("star", IconName::Star, star)
                            .when(favorite, |b| b.text_color(rgb(0xf59e0b)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.edit(|data| {
                                    if let Some(p) = data.profiles.iter_mut().find(|p| p.id == id) {
                                        p.favorite = !p.favorite;
                                    }
                                });
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(44.))
                    .rounded_full()
                    .bg(distro.map_or_else(|| tint(&profile.name), |d| rgb(d.2)))
                    .text_color(rgb(0xffffff))
                    .text_lg()
                    .font_weight(FontWeight::BOLD)
                    // El anillo repite el entorno, que además va escrito debajo.
                    .when(env != Env::None, |d| {
                        d.border_3().border_color(env_color(env))
                    })
                    .map(|d| match distro {
                        Some((.., Some(logo))) => {
                            d.child(svg().path(logo).size(px(26.)).text_color(rgb(0xffffff)))
                        }
                        Some((_, "", ..)) => d.child(Icon::new(IconName::Server)),
                        Some((_, mark, ..)) => d.child(mark),
                        None => d.child(initials.to_uppercase()),
                    }),
            )
            .child(
                div()
                    .w_full()
                    .truncate()
                    .text_center()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(profile.name.clone()),
            )
            .child(
                div()
                    .w_full()
                    .truncate()
                    .text_center()
                    .text_xs()
                    .text_color(muted)
                    .child(match distro {
                        Some((name, ..)) => format!("{name} · {endpoint}"),
                        None => endpoint,
                    }),
            )
            .child(
                div()
                    .h(px(16.))
                    .text_xs()
                    .text_color(env_color(env))
                    .when(env != Env::None, |d| d.child(env.label())),
            )
            .child(
                Button::new(("connect", id as usize))
                    .outline()
                    .small()
                    .w_full()
                    .label("Conectar")
                    .on_click(cx.listener(move |this, _, window, cx| this.connect(id, window, cx))),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        icon_button("edit", IconName::Pencil, "Editar host").on_click(
                            cx.listener(move |this, _, window, cx| this.edit_host(id, window, cx)),
                        ),
                    )
                    .child(
                        icon_button("copy", IconName::Copy, "Duplicar host").on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.edit(|data| data.duplicate_profile(id));
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        icon_button("delete", IconName::Trash, "Eliminar host")
                            .when(confirming, |b| b.label("¿Borrar?"))
                            .on_click(cx.listener(move |this, _, _, cx| this.delete_host(id, cx))),
                    ),
            )
    }

    /// Anima la llegada de un host a su grupo.
    fn celebrate(&mut self, id: Id, cx: &mut Context<Self>) {
        self.drops += 1;
        let drop = self.drops;
        self.landed = Some((id, drop));
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1400))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.landed == Some((id, drop)) {
                    this.landed = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Miniatura de un grupo con varias máquinas; al abrirlo se ven.
    fn folder(&self, name: &str, members: &[&Profile], cx: &mut Context<Self>) -> AnyElement {
        let key = group_key(name);
        let accent = cx.theme().primary;
        let landed = self
            .landed
            .filter(|(id, _)| members.iter().any(|p| p.id == *id));
        let mut shown: Vec<&Profile> = members.to_vec();
        if let Some((id, _)) = landed {
            shown.sort_by_key(|p| p.id != id);
        }
        let minis = shown.into_iter().take(4).map(|p| {
            let mini = div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(32.))
                .rounded_full()
                .bg(workspace::distro(&p.os).map_or_else(|| tint(&p.name), |d| rgb(d.2)))
                .text_color(rgb(0xffffff))
                .text_xs()
                .child(p.name.chars().take(2).collect::<String>().to_uppercase());
            match landed.filter(|(id, _)| *id == p.id) {
                Some((_, drop)) => mini
                    .with_animation(
                        ("mini-landing", drop),
                        Animation::new(Duration::from_millis(600)).with_easing(ease_out_quint()),
                        |d, t| {
                            d.size(px(32. + 36. * (1. - t)))
                                .border_2()
                                .border_color(rgba(0xffffffff))
                        },
                    )
                    .into_any_element(),
                None => mini.into_any_element(),
            }
        });
        let open = |key: String| {
            move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                this.open_group = Some(key.clone());
                cx.notify();
            }
        };
        let folder = div()
            .id(SharedString::from(format!("folder-{key}")))
            .flex()
            .flex_col()
            .items_center()
            .justify_between()
            .gap_2()
            .w(px(168.))
            .px_3()
            .py_2()
            .rounded(px(18.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .cursor_pointer()
            .hover(|d| d.border_color(accent).shadow_md())
            .on_click(cx.listener(open(key.clone())))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_center()
                    .gap_1()
                    .w(px(72.))
                    .pt_2()
                    .children(minis),
            )
            .child(
                div()
                    .w_full()
                    .truncate()
                    .text_center()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name.to_string()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .map(|d| match landed {
                        Some(_) => d
                            .text_color(accent)
                            .font_weight(FontWeight::BOLD)
                            .child(format!("¡Adentro! {} hosts", members.len())),
                        None => d.child(format!("{} hosts", members.len())),
                    }),
            )
            .child(
                Button::new(SharedString::from(format!("open-{key}")))
                    .outline()
                    .small()
                    .w_full()
                    .label("Abrir")
                    .on_click(cx.listener(open(key))),
            );
        let Some((_, drop)) = landed else {
            return folder.into_any_element();
        };
        // Un salto y un brillo que se apaga.
        folder
            .with_animation(
                ("folder-landing", drop),
                Animation::new(Duration::from_millis(900)),
                move |d, t| {
                    let fade = 1. - t;
                    let jump = (t * std::f32::consts::PI * 3.).sin().abs() * fade * fade;
                    d.relative()
                        .top(px(-18. * jump))
                        .border_2()
                        .border_color(accent)
                        .bg(accent.opacity(0.35 * fade))
                },
            )
            .into_any_element()
    }

    /// La carpeta abierta, al centro; un clic fuera la cierra.
    fn folder_modal(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let key = self.open_group.clone()?;
        if !matches!(self.panel, Panel::Hosts) || self.flat_hosts {
            return None;
        }
        let data = &self.current_vault()?.data;
        let name = data.group_named(&key)?.name.clone();
        let mut members: Vec<&Profile> = data
            .profiles
            .iter()
            .filter(|p| {
                data.groups
                    .iter()
                    .any(|g| Some(g.id) == p.group && group_key(&g.name) == key)
            })
            .collect();
        if members.len() < 2 {
            return None;
        }
        members.sort_by_key(|p| p.name.to_lowercase());
        // Ancho justo para las fichas, hasta cuatro por fila.
        let columns = members.len().min(4) as f32;
        let width = columns * 168. + (columns - 1.) * 12. + 42.;
        let tiles: Vec<_> = members
            .into_iter()
            .map(|p| self.tile(data, p, cx).into_any_element())
            .collect();
        let close = Button::new("close-folder")
            .ghost()
            .small()
            .icon(IconName::X)
            .tooltip("Cerrar grupo")
            .accessibility_label("Cerrar grupo")
            .on_click(cx.listener(|this, _, _, cx| {
                this.open_group = None;
                cx.notify();
            }));
        let panel = div()
            .id("folder-panel")
            .flex()
            .flex_col()
            .gap_3()
            .w(px(width))
            .max_w_full()
            .max_h_full()
            .p_5()
            .rounded(px(22.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .shadow_lg()
            // Los clics dentro no llegan al fondo.
            .occlude()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(name))
                    .child(close),
            )
            .child(
                div()
                    .id("folder-hosts")
                    .flex()
                    .flex_wrap()
                    .justify_center()
                    .gap_3()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(tiles),
            );
        let animation = || Animation::new(Duration::from_millis(220)).with_easing(ease_out_quint());
        Some(
            div()
                .id("folder-modal")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .bg(rgba(0x000000a0))
                .occlude()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.open_group = None;
                    cx.notify();
                }))
                // Sube mientras aparece.
                .child(panel.with_animation(
                    SharedString::from(format!("panel-{key}")),
                    animation(),
                    |d, t| d.relative().top(px(48. * (1. - t))),
                ))
                .with_animation(
                    SharedString::from(format!("fade-{key}")),
                    animation(),
                    |d, t| d.opacity(t),
                ),
        )
    }

    fn set_flat_hosts(&mut self, flat: bool, cx: &mut Context<Self>) {
        self.flat_hosts = flat;
        self.open_group = None;
        if let Some(dir) = &self.dir {
            let marker = dir.join("flat-hosts");
            let saved = match flat {
                true => std::fs::write(&marker, ""),
                false => match std::fs::remove_file(&marker) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    done => done,
                },
            };
            if let Err(e) = saved {
                self.message = Some(format!("No se guardó la vista: {e}"));
            }
        }
        cx.notify();
    }

    fn hosts(&self, data: &Data, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let quick = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w(px(280.))
                    .child(Input::new(&self.inputs.quick).prefix(Icon::new(IconName::Zap))),
            )
            .child(
                div().w(px(280.)).child(
                    Input::new(&self.inputs.quick_password)
                        .prefix(Icon::new(IconName::KeyRound))
                        .mask_toggle(),
                ),
            )
            .child(
                Button::new("quick")
                    .primary()
                    .label("Conectar")
                    .on_click(cx.listener(|this, _, window, cx| this.quick_connect(window, cx))),
            );
        let search = Self::value(&self.inputs.search, cx).to_lowercase();
        // El nombre del primer grupo igual salvo mayúsculas: así se juntan.
        let group_name = |profile: &Profile| {
            data.groups
                .iter()
                .find(|g| Some(g.id) == profile.group)
                .and_then(|g| data.group_named(&g.name))
                .map(|g| g.name.clone())
        };
        let mut shown: Vec<(u8, String, &Profile)> = data
            .profiles
            .iter()
            .filter_map(|p| {
                let group = group_name(p);
                let haystack = format!(
                    "{} {} {} {}",
                    p.name,
                    p.host,
                    p.user.as_deref().unwrap_or_default(),
                    group.as_deref().unwrap_or_default()
                );
                haystack.to_lowercase().contains(&search).then(|| {
                    let (rank, section) = match group {
                        _ if p.favorite => (0, "Favoritos".to_string()),
                        Some(group) => (1, group),
                        None => (2, "Sin grupo".to_string()),
                    };
                    (rank, section, p)
                })
            })
            .collect();
        shown.sort_by_key(|(rank, section, p)| {
            (*rank, section.to_lowercase(), p.name.to_lowercase())
        });
        // Buscando se ven los hosts sueltos, sin carpetas.
        let folders = !self.flat_hosts && search.is_empty();
        let mut groups: BTreeMap<String, (String, Vec<&Profile>)> = BTreeMap::new();
        if folders {
            let mut all: Vec<&Profile> = data.profiles.iter().collect();
            all.sort_by_key(|p| p.name.to_lowercase());
            for p in all {
                if let Some(name) = group_name(p) {
                    let entry = groups.entry(group_key(&name));
                    entry.or_insert((name, Vec::new())).1.push(p);
                }
            }
        }
        if folders {
            shown.retain(|(rank, ..)| *rank != 1);
        }
        let mut sections: Vec<(String, Vec<AnyElement>)> = Vec::new();
        for (_, section, profile) in &shown {
            if sections.last().is_none_or(|(name, _)| name != section) {
                sections.push((section.clone(), Vec::new()));
            }
            let tile = self.tile(data, profile, cx);
            let tile = match self.landed.filter(|(id, _)| *id == profile.id) {
                Some((_, drop)) => div()
                    .child(tile)
                    .with_animation(
                        ("tile-landing", drop),
                        Animation::new(Duration::from_millis(500)).with_easing(ease_out_quint()),
                        |d, t| d.relative().top(px(-40. * (1. - t))).opacity(t),
                    )
                    .into_any_element(),
                None => tile.into_any_element(),
            };
            if let Some((_, tiles)) = sections.last_mut() {
                tiles.push(tile);
            }
        }
        if folders {
            let tiles: Vec<AnyElement> = groups
                .values()
                .filter_map(|(name, members)| match members.as_slice() {
                    // Un favorito solo ya está arriba.
                    [only] => (!only.favorite).then(|| {
                        let tile = div().flex().child(self.tile(data, only, cx));
                        drop_into(tile, name.clone(), cx).into_any_element()
                    }),
                    _ => {
                        let folder = div().flex().child(self.folder(name, members, cx));
                        Some(drop_into(folder, name.clone(), cx).into_any_element())
                    }
                })
                .collect();
            if !tiles.is_empty() {
                let at = usize::from(shown.first().is_some_and(|(rank, ..)| *rank == 0));
                sections.insert(at, ("Grupos".to_string(), tiles));
            }
        }
        let views = [(false, "Carpetas"), (true, "Secciones")].map(|(flat, label)| {
            Button::new(label)
                .small()
                .label(label)
                .map(|b| {
                    if flat == self.flat_hosts {
                        b.primary()
                    } else {
                        b.outline()
                    }
                })
                .on_click(cx.listener(move |this, _, _, cx| this.set_flat_hosts(flat, cx)))
        });
        let mut list = Vec::new();
        for (name, tiles) in sections {
            let target = data.group_named(&name).map(|g| g.name.clone());
            let section = div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_xs().text_color(muted).child(name))
                .child(div().flex().flex_wrap().gap_3().children(tiles));
            // En «Secciones», la franja entera de un grupo recibe hosts.
            list.push(match target {
                Some(name) => drop_into(section, name, cx),
                None => section,
            });
        }
        let mut used: Vec<&Profile> = data.profiles.iter().filter(|p| p.last_used > 0).collect();
        used.sort_by_key(|p| std::cmp::Reverse(p.last_used));
        let recent: Vec<_> = used
            .into_iter()
            .take(5)
            .map(|profile| {
                let id = profile.id;
                Button::new(("recent", id as usize))
                    .ghost()
                    .small()
                    .label(profile.name.clone())
                    .on_click(cx.listener(move |this, _, window, cx| this.connect(id, window, cx)))
                    .into_any_element()
            })
            .collect();
        let count = match data.profiles.len() {
            1 => "1 host".to_string(),
            n => format!("{n} hosts"),
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .child(title(data.name.clone()))
                    .child(div().text_sm().text_color(muted).child(count))
                    .child(div().flex_1())
                    .child(div().flex().gap_1().children(views))
                    .child(div().w(px(340.)).child(Input::new(&self.inputs.search))),
            )
            .child(quick)
            .when(!recent.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .child(hint("Recientes", cx))
                        .children(recent),
                )
            })
            .when(data.profiles.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_3()
                        .py_8()
                        .child(pudu(8.))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Aún no hay hosts en este vault"),
                        )
                        .child(hint(
                            "Crea uno o impórtalos desde el menú de la izquierda.",
                            cx,
                        )),
                )
            })
            .child(div().flex().flex_col().gap_4().children(list))
    }

    fn new_vault(&self, cx: &mut Context<Self>) -> Div {
        sheet(cx)
            .child(heading("Nuevo vault", "Tus hosts y secretos, cifrados en este equipo.", cx))
            .child(Input::new(&self.inputs.name))
            .child(Input::new(&self.inputs.password).mask_toggle())
            .child(Input::new(&self.inputs.repeat).mask_toggle())
            .child(Input::new(&self.inputs.idle))
            .child(
                Button::new("with-password")
                    .primary()
                    .icon(IconName::Lock)
                    .label("Crear con contraseña")
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.create_vault(true, window, cx))),
            )
            .child(hint("Si la olvidas, el vault no se puede recuperar.", cx))
            .child(
                Button::new("no-password")
                    .outline()
                    .label("Crear sin contraseña")
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.create_vault(false, window, cx))),
            )
            .child(hint("La clave queda en el almacén del sistema: quien use tu cuenta del equipo podrá abrirlo.", cx))
    }

    fn add_host_form(&self, cx: &mut Context<Self>) -> Div {
        let i = &self.inputs;
        let current = self.protocol;
        let muted = cx.theme().muted_foreground;
        let section = |text: &'static str| div().pt_2().text_xs().text_color(muted).child(text);
        let selector = div()
            .id("protocol")
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().input)
            .cursor_pointer()
            .child(div().flex_1().child(current.label()))
            .child(Icon::new(IconName::ChevronDown))
            .on_click(cx.listener(|this, _, _, cx| {
                this.picking_protocol = !this.picking_protocol;
                cx.notify();
            }));
        let options = Protocol::ALL.map(|protocol| {
            div()
                .id(protocol.label())
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .text_sm()
                .when(protocol == current, |d| d.text_color(cx.theme().primary))
                .child(div().flex_1().child(protocol.label()))
                .cursor_pointer()
                .hover(|d| d.bg(cx.theme().secondary))
                .when(protocol == current, |d| d.child(Icon::new(IconName::Check)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.protocol = protocol;
                    this.port_hint(window, cx);
                    this.picking_protocol = false;
                    cx.notify();
                }))
        });
        let form = form()
            .child(title(if self.editing.is_some() {
                "Editar host"
            } else {
                "Nuevo host"
            }))
            .child(section("PROTOCOLO"))
            .child(selector)
            .when(self.picking_protocol, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().border)
                        .children(options),
                )
            })
            .child(Input::new(&i.host_name));
        let password = || Input::new(&i.host_password).mask_toggle();
        let labeled = |text: &'static str, input: &Entity<InputState>| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_xs().text_color(muted).child(text))
                .child(Input::new(input))
        };
        let form = if current.is_url() {
            form.child(labeled("URL", &i.address)).child(hint(
                match current {
                    Protocol::Web => "Se abre en tu navegador.",
                    Protocol::WebDav => "https://usuario@host/ruta",
                    _ => {
                        "postgres://usuario@host/base, mysql://, sqlserver:// o sqlite:C:\\ruta.db"
                    }
                },
                cx,
            ))
        } else {
            form.child(
                div()
                    .flex()
                    .gap_2()
                    .child(labeled("Host / IP", &i.address).flex_1())
                    .child(labeled("Puerto", &i.port).w(px(90.))),
            )
            .child(Input::new(&i.user))
        };
        let form = if current == Protocol::Web {
            form
        } else {
            form.child(password())
        };
        let form = form.when(current == Protocol::Ftp, |f| {
            f.child(hint(
                "FTPS. Con ftp:// delante del host va sin cifrar: la contraseña viaja en claro.",
                cx,
            ))
        });
        let advanced = div()
            .id("advanced")
            .flex()
            .items_center()
            .pt_2()
            .cursor_pointer()
            .text_sm()
            .text_color(muted)
            .child(div().flex_1().child("Avanzado"))
            .child(Icon::new(if self.advanced {
                IconName::ChevronUp
            } else {
                IconName::ChevronDown
            }))
            .on_click(cx.listener(|this, _, _, cx| {
                this.advanced = !this.advanced;
                cx.notify();
            }));
        let form = form.child(advanced);
        if !self.advanced {
            return form;
        }
        let form = match current {
            Protocol::Web => form,
            Protocol::Ssh => form
                .child(Input::new(&i.key_file))
                .child(Input::new(&i.identity))
                .child(Input::new(&i.jump))
                .child(
                    Button::new("persistent")
                        .map(|b| {
                            if self.host_persistent {
                                b.primary()
                            } else {
                                b.outline()
                            }
                        })
                        .label(if self.host_persistent {
                            "Persistente con tmux: sí"
                        } else {
                            "Persistente con tmux: no"
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.host_persistent = !this.host_persistent;
                            cx.notify();
                        })),
                )
                .child(hint(
                    "La terminal sigue viva en el servidor si se corta. Requiere tmux allá.",
                    cx,
                )),
            Protocol::Ftp | Protocol::WebDav => form.child(Input::new(&i.identity)),
            Protocol::Database | Protocol::Vnc | Protocol::Rdp => form
                .child(Input::new(&i.identity))
                .child(Input::new(&i.jump)),
        };
        let written = Self::value(&i.group, cx).trim().to_string();
        let typed = group_key(&written);
        let existing: BTreeMap<String, String> = self
            .current_vault()
            .into_iter()
            .flat_map(|v| v.data.groups.iter().rev())
            .map(|g| (group_key(&g.name), g.name.clone()))
            .collect();
        let unknown = !typed.is_empty() && !existing.contains_key(&typed);
        let chips = existing.into_iter().map(|(key, name)| {
            let selected = key == typed;
            Button::new(SharedString::from(format!("pick-group-{key}")))
                .small()
                .label(name.clone())
                .map(|b| if selected { b.primary() } else { b.outline() })
                .on_click(cx.listener(move |this, _, window, cx| {
                    let value = if selected { "" } else { name.as_str() };
                    this.set(&this.inputs.group.clone(), value, window, cx);
                    cx.notify();
                }))
        });
        let form = form
            .child(Input::new(&i.group))
            .child(div().flex().flex_wrap().gap_1().children(chips))
            .when(unknown, |f| {
                f.child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(format!("Al guardar se creará el grupo «{written}»")),
                )
            });
        form.child(env_picker(
            "host-env",
            self.host_env,
            |this, env| this.host_env = env,
            cx,
        ))
    }

    /// Fuera de la zona con scroll: los botones no se pierden en ventanas bajas.
    fn host_actions(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_none()
            .gap_2()
            .pt_2()
            .justify_end()
            .child(
                Button::new("cancel")
                    .ghost()
                    .label("Cancelar")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.reset_host_form(window, cx);
                        this.panel = Panel::Hosts;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("save-host")
                    .outline()
                    .label("Guardar")
                    .on_click(cx.listener(|this, _, window, cx| this.save_host(window, cx))),
            )
            .child(
                Button::new("connect-host")
                    .primary()
                    .label("Conectar")
                    .on_click(cx.listener(|this, _, window, cx| this.connect_form(window, cx))),
            )
    }

    fn manage(&self, data: &Data, cx: &mut Context<Self>) -> Div {
        let i = &self.inputs;
        let muted = cx.theme().muted_foreground;
        let row = |name: String, detail: String| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(name))
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .text_sm()
                        .text_color(muted)
                        .child(detail),
                )
        };
        let identities: Vec<_> = data
            .identities
            .iter()
            .map(|identity| {
                let id = identity.id;
                let secret = if identity.secret_ref.is_some() {
                    " · con contraseña"
                } else {
                    ""
                };
                row(identity.name.clone(), format!("{}{secret}", identity.user)).child(
                    Button::new(("drop-identity", id as usize))
                        .ghost()
                        .small()
                        .icon(IconName::Trash)
                        .tooltip("Eliminar identidad")
                        .accessibility_label("Eliminar identidad")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.edit(|data| data.remove_identity(id));
                            cx.notify();
                        })),
                )
            })
            .collect();
        let groups: Vec<_> = data
            .groups
            .iter()
            .map(|group| {
                let id = group.id;
                let hosts = data.profiles.iter().filter(|p| p.group == Some(id)).count();
                row(
                    group.name.clone(),
                    format!("{hosts} hosts · {}", group.env.label()),
                )
                .child(
                    Button::new(("drop-group", id as usize))
                        .ghost()
                        .small()
                        .icon(IconName::Trash)
                        .tooltip("Eliminar grupo")
                        .accessibility_label("Eliminar grupo")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.edit(|data| data.remove_group(id));
                            cx.notify();
                        })),
                )
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                form()
                    .child(title("Identidades"))
                    .child(hint(
                        "Un usuario y contraseña que comparten varios hosts.",
                        cx,
                    ))
                    .children(identities)
                    .child(Input::new(&i.identity_name))
                    .child(Input::new(&i.identity_user))
                    .child(Input::new(&i.identity_password).mask_toggle())
                    .child(
                        Button::new("save-identity")
                            .primary()
                            .label("Guardar identidad")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.save_identity(window, cx)),
                            ),
                    ),
            )
            .child(
                form()
                    .child(title("Grupos"))
                    .child(hint(
                        "Sus hosts heredan lo que no definan. Repetir un nombre lo reemplaza.",
                        cx,
                    ))
                    .children(groups)
                    .child(Input::new(&i.group_name))
                    .child(Input::new(&i.group_user))
                    .child(Input::new(&i.group_port))
                    .child(Input::new(&i.group_identity))
                    .child(Input::new(&i.group_jump))
                    .child(env_picker(
                        "group-env",
                        self.group_env,
                        |this, env| this.group_env = env,
                        cx,
                    ))
                    .child(
                        Button::new("save-group")
                            .primary()
                            .label("Guardar grupo")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.save_group(window, cx)),
                            ),
                    ),
            )
    }

    fn import_preview(&self, preview: &Preview, cx: &mut Context<Self>) -> Div {
        form()
            .child(title(format!(
                "Se importarán {} hosts",
                preview.entries.len()
            )))
            .children(preview.entries.iter().map(|e| {
                let secret = if e.secret.is_some() {
                    " · con credencial"
                } else {
                    ""
                };
                let kind = e.profile.protocol.label();
                let secret = match e.tunnels.len() {
                    0 => secret.to_string(),
                    count => format!("{secret} · túneles: {count}"),
                };
                div().child(format!(
                    "{} → {} ({kind}{secret})",
                    e.profile.name, e.profile.host
                ))
            }))
            .when(preview.entries.iter().any(|e| e.secret.is_some()), |d| {
                d.child(hint(
                    "El archivo trae contraseñas o claves sin cifrar: bórralo después de importar.",
                    cx,
                ))
            })
            .children(preview.warnings.iter().map(|w| {
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(w.clone())
            }))
            .child(
                Button::new("apply")
                    .primary()
                    .label("Importar")
                    .on_click(cx.listener(|this, _, _, cx| this.apply_import(cx))),
            )
    }

    fn lock_screen(&self, cx: &mut Context<Self>) -> Div {
        sheet(cx)
            .child(heading(
                "Vault bloqueado",
                "Escribe tu contraseña maestra.",
                cx,
            ))
            .child(Input::new(&self.inputs.password).mask_toggle())
            .child(
                Button::new("unlock")
                    .primary()
                    .icon(IconName::LockOpen)
                    .label(if self.busy {
                        "Abriendo…"
                    } else {
                        "Desbloquear"
                    })
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.unlock(window, cx))),
            )
    }
}

impl Render for Pudu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let terminal = match self.panel {
            Panel::Terminal(id) => self
                .tabs
                .iter()
                .find(|t| t.id() == id)
                .map(|t| t.view.clone()),
            _ => None,
        };
        let content = if let Some(view) = terminal {
            self.panes(view, cx)
        } else {
            let vault = self.current_vault();
            let locked = vault.is_none() && !self.vaults.is_empty();
            // Sin vault abierto solo hay un formulario, centrado.
            let gate = match (&self.panel, vault) {
                (Panel::NewVault, _) => Some(self.new_vault(cx)),
                (_, None) if locked => Some(self.lock_screen(cx)),
                (_, None) => Some(self.new_vault(cx)),
                _ => None,
            };
            let drawer = match (&self.panel, vault) {
                _ if gate.is_some() => None,
                (Panel::AddHost, _) => Some(self.add_host_form(cx)),
                (Panel::Import(preview), _) => Some(self.import_preview(preview, cx)),
                (Panel::Manage, Some(vault)) => Some(self.manage(&vault.data, cx)),
                (Panel::Themes, _) => {
                    Some(form().child(title("Apariencia")).child(self.themes(cx)))
                }
                (Panel::Sponsor, _) => Some(self.sponsor_panel(cx)),
                (Panel::Tunnels, Some(vault)) => Some(self.tunnel_form(&vault.data, cx)),
                (Panel::Settings, Some(_)) => Some(self.settings_panel(cx)),
                _ => None,
            };
            let centered = gate.is_some();
            let body = gate.or_else(|| {
                vault.map(|v| match self.panel {
                    Panel::Tunnels => self.tunnel_list(&v.data, cx),
                    _ => self.hosts(&v.data, cx),
                })
            });
            let list = div()
                .id("content")
                .flex_1()
                .h_full()
                .overflow_y_scroll()
                .p_6()
                .when(centered, |d| d.flex().flex_col().items_center())
                .children(body);
            let actions = (drawer.is_some() && matches!(self.panel, Panel::AddHost))
                .then(|| self.host_actions(cx));
            let drawer = drawer.map(|body| {
                div()
                    .id("drawer")
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w(px(400.))
                    .h_full()
                    .p_4()
                    .gap_2()
                    .bg(cx.theme().sidebar)
                    .border_l_1()
                    .border_color(cx.theme().border)
                    .child(
                        div().flex().justify_end().child(
                            Button::new("close-drawer")
                                .ghost()
                                .small()
                                .icon(IconName::X)
                                .tooltip("Cerrar panel")
                                .accessibility_label("Cerrar panel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.panel = Panel::Hosts;
                                    cx.notify();
                                })),
                        ),
                    )
                    .child(
                        div()
                            .id("drawer-body")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(body),
                    )
                    .children(actions)
            });
            div()
                .flex()
                .flex_1()
                .overflow_hidden()
                .child(list)
                .children(drawer)
                .into_any_element()
        };
        let message = self.message.clone().map(|message| {
            div()
                .id("message")
                .flex()
                .gap_2()
                .m_2()
                .max_h(px(160.))
                .overflow_y_scroll()
                .p_3()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().danger)
                .cursor_pointer()
                .child(Icon::new(IconName::TriangleAlert))
                .child(div().flex_1().child(message))
                .child(Icon::new(IconName::X))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.message = None;
                    cx.notify();
                }))
        });

        let open = self.current_vault().is_some();
        let title_bar = self.title_bar(cx).into_any_element();
        // Las herramientas son de la sesión: fuera de una pestaña no ocupan sitio.
        self.sync_live(cx);
        let session = open && self.active_tab().is_some_and(|t| t.terminal.is_some());
        let tool_bar = session.then(|| self.tool_bar(cx));
        let tools = if session { self.tool_panel(cx) } else { None };
        let status = open.then(|| self.status_bar(cx));
        let center = div()
            .flex()
            .flex_col()
            .flex_1()
            .h_full()
            .overflow_hidden()
            .children(tool_bar)
            .children(message)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .overflow_hidden()
                    .child(content)
                    .children(tools),
            );
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            // Actividad del usuario para el bloqueo por inactividad; la salida de terminal no cuenta.
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                this.last_activity = Instant::now();
                if event.keystroke.key == "escape"
                    && matches!(this.panel, Panel::Hosts)
                    && this.open_group.take().is_some()
                {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .on_mouse_move(cx.listener(|this, _, _, _| this.last_activity = Instant::now()))
            .child(title_bar)
            .children(self.update_bar(cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .overflow_hidden()
                    .relative()
                    .child(self.sidebar(cx))
                    .child(center)
                    .children(self.folder_modal(cx)),
            )
            .children(status)
            .children(self.splash(cx))
    }
}

/// Miniatura de una sesión al pasar el ratón por su pestaña.
#[derive(Clone)]
enum Thumbnail {
    Terminal(Entity<TerminalView>),
    Desktop(Entity<DesktopView>),
}

impl Render for Thumbnail {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let frame = div()
            .p_1()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover);
        let frame = match self {
            Thumbnail::Terminal(view) => frame.child(view.read(cx).thumbnail()),
            Thumbnail::Desktop(view) => match view.read(cx).thumbnail() {
                Some(picture) => frame.child(picture),
                None => frame.text_xs().child("Sin imagen todavía"),
            },
        };
        // El cuadro sale junto al puntero: se baja para no tapar las demás pestañas.
        div().pt(px(28.)).child(frame)
    }
}
