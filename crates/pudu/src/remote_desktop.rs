//! Pestaña de escritorio remoto (RDP y VNC): pinta la imagen recibida y envía teclado y ratón.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::ActiveTheme;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pudu_core::desktop::{self, Button, Input, Key, Shared};
use pudu_core::model::{Protocol, Target};
use pudu_core::net;
use pudu_core::ssh::SshError;
use tokio::sync::{mpsc, oneshot};

use crate::terminal::{RUNTIME, TrustHost, Unknown, trust_notice, unknown_of};

pub struct DesktopView {
    screen: Shared,
    input: mpsc::UnboundedSender<Input>,
    image: Option<Arc<RenderImage>>,
    version: u64,
    bounds: Bounds<Pixels>,
    pub focus: FocusHandle,
    held: Modifiers,
    status: Option<String>,
    unknown: Option<Unknown>,
    /// VNC sin salto SSH: imagen y teclado viajan sin cifrar.
    exposed: bool,
    /// Último texto que ambos lados ya tienen, para no devolverlo en bucle.
    shared: String,
    _frames: Task<()>,
}

impl EventEmitter<TrustHost> for DesktopView {}

/// `route` son los saltos y, al final, el escritorio de destino.
pub struct Destination {
    pub protocol: Protocol,
    pub route: Vec<Target>,
    pub password: String,
    pub known: BTreeMap<String, String>,
}

async fn session(
    to: Destination,
    screen: Shared,
    input: mpsc::UnboundedReceiver<Input>,
) -> Result<(), SshError> {
    let Destination {
        protocol,
        route,
        password,
        known,
    } = to;
    let link = net::open(&route, &known).await?;
    let Some(target) = route.into_iter().next_back() else {
        return Ok(());
    };
    if protocol == Protocol::Vnc {
        return desktop::vnc(link, password, screen, input).await;
    }
    let pinned = known
        .get(&format!("tls:{}:{}", target.host, target.port))
        .cloned();
    let rdp = desktop::Rdp {
        host: target.host,
        port: target.port,
        user: target.user,
        password,
        pinned,
        size: (1600, 900),
    };
    desktop::rdp(link, rdp, screen, input).await
}

/// Teclas de control y atajos. `None` = es texto y llega por el método de entrada,
/// que ya resuelve la distribución del teclado, las tildes y AltGr.
fn key_of(key: &Keystroke) -> Option<Key> {
    let named = match key.key.as_str() {
        "enter" => Key::Enter,
        "escape" => Key::Escape,
        "backspace" => Key::Backspace,
        "tab" => Key::Tab,
        "delete" => Key::Delete,
        "insert" => Key::Insert,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" => Key::PageUp,
        "pagedown" => Key::PageDown,
        "left" => Key::Left,
        "up" => Key::Up,
        "right" => Key::Right,
        "down" => Key::Down,
        name => {
            if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse().ok()) {
                return Some(Key::F(n));
            }
            let mods = key.modifiers;
            // AltGr llega como Ctrl+Alt: es texto, no un atajo.
            let shortcut = mods.platform || (mods.control != mods.alt);
            let first = match name {
                "space" => ' ',
                _ => {
                    let mut chars = name.chars();
                    let first = chars.next()?;
                    chars.next().is_none().then_some(first)?
                }
            };
            return shortcut.then_some(Key::Char(first));
        }
    };
    Some(named)
}

impl DesktopView {
    pub fn new(to: Destination, cx: &mut Context<Self>) -> Self {
        let screen = Shared::default();
        let (input, commands) = mpsc::unbounded_channel();
        let exposed = to.protocol == Protocol::Vnc && to.route.len() == 1;
        let (mut done, mut ended) = oneshot::channel();
        let mut status = Some("Conectando…".to_string());
        match RUNTIME.as_ref() {
            Ok(runtime) => {
                let (handle, screen) = (runtime.handle().clone(), screen.clone());
                runtime.spawn_blocking(move || {
                    handle.block_on(async move {
                        let result = tokio::select! {
                            result = session(to, screen, commands) => Some(result),
                            // Se cerró la pestaña: se abandona la conexión.
                            () = done.closed() => None,
                        };
                        if let Some(result) = result {
                            let _ = done.send(result);
                        }
                    });
                });
            }
            Err(error) => status = Some(format!("No se pudo iniciar la red: {error}")),
        }
        let frames = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(33))
                    .await;
                let result = ended.try_recv();
                let finished = !matches!(result, Err(oneshot::error::TryRecvError::Empty));
                let alive = this.update(cx, |this, cx| {
                    this.refresh(cx);
                    match result {
                        Ok(Ok(())) => this.status = Some("Sesión cerrada".into()),
                        Ok(Err(error)) => match unknown_of(&error) {
                            Some(unknown) => {
                                (this.unknown, this.status) = (Some(unknown), None);
                            }
                            None => this.status = Some(error.to_string()),
                        },
                        Err(oneshot::error::TryRecvError::Closed) => {
                            this.status = Some("La conexión se interrumpió".into());
                        }
                        Err(oneshot::error::TryRecvError::Empty) => return,
                    }
                    cx.notify();
                });
                if finished || alive.is_err() {
                    break;
                }
            }
        });
        DesktopView {
            screen,
            input,
            image: None,
            version: 0,
            bounds: Bounds::default(),
            focus: cx.focus_handle(),
            held: Modifiers::default(),
            status,
            unknown: None,
            exposed,
            shared: String::new(),
            _frames: frames,
        }
    }

    /// Convierte la última imagen en una textura, solo si cambió.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let mut screen = self.screen.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(text) = screen.clipboard.take() {
            self.shared.clone_from(&text);
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        if screen.version == self.version {
            return;
        }
        self.version = screen.version;
        let frame = image::RgbaImage::from_raw(
            u32::from(screen.width),
            u32::from(screen.height),
            screen.pixels.clone(),
        );
        drop(screen);
        let Some(frame) = frame else { return };
        // GPUI espera BGRA, que es como llega.
        let image = Arc::new(RenderImage::new(vec![image::Frame::new(frame)]));
        if let Some(old) = self.image.replace(image) {
            cx.drop_image(old, None);
        }
        self.status = None;
        cx.notify();
    }

    fn send(&self, input: Input) {
        // Si la sesión terminó no hay a quién enviarlo; el aviso ya está en pantalla.
        let _ = self.input.send(input);
    }

    /// Posición de la ventana en coordenadas del escritorio remoto.
    fn at(&self, position: Point<Pixels>) -> Option<(u16, u16)> {
        let screen = self.screen.lock().unwrap_or_else(|p| p.into_inner());
        let (width, height) = (f32::from(screen.width), f32::from(screen.height));
        let (w, h) = (
            f32::from(self.bounds.size.width),
            f32::from(self.bounds.size.height),
        );
        if width == 0. || height == 0. || w <= 0. || h <= 0. {
            return None;
        }
        let scale = (w / width).min(h / height);
        let x = f32::from(position.x - self.bounds.origin.x) - (w - width * scale) / 2.;
        let y = f32::from(position.y - self.bounds.origin.y) - (h - height * scale) / 2.;
        let clamp = |v: f32, top: f32| (v / scale).clamp(0., top - 1.) as u16;
        Some((clamp(x, width), clamp(y, height)))
    }

    /// El portapapeles local llega al remoto solo cuando se está usando su pestaña.
    fn share_clipboard(&mut self, cx: &mut Context<Self>) {
        const LIMIT: usize = 1024 * 1024;
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
            && text != self.shared
            && text.len() <= LIMIT
        {
            self.shared.clone_from(&text);
            self.send(Input::Clipboard(text));
        }
    }

    fn click(&mut self, button: Button, down: bool, position: Point<Pixels>) {
        if let Some((x, y)) = self.at(position) {
            self.send(Input::Button { button, down, x, y });
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = key_of(&event.keystroke) else {
            return;
        };
        self.share_clipboard(cx);
        self.tap(key);
        cx.stop_propagation();
    }

    fn tap(&self, key: Key) {
        for down in [true, false] {
            self.send(Input::Key { key, down });
        }
    }

    fn on_modifiers(
        &mut self,
        event: &ModifiersChangedEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Al pulsar Ctrl, antes de que llegue la V de pegar.
        self.share_clipboard(cx);
        let now = event.modifiers;
        let before = std::mem::replace(&mut self.held, now);
        for (was, is, key) in [
            (before.control, now.control, Key::Control),
            (before.alt, now.alt, Key::Alt),
            (before.shift, now.shift, Key::Shift),
            (before.platform, now.platform, Key::Meta),
        ] {
            if was != is {
                self.send(Input::Key { key, down: is });
            }
        }
    }
}

/// Solo interesa el texto confirmado; no hay documento que consultar.
impl EntityInputHandler for DesktopView {
    fn text_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        _: &mut Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }
    fn marked_text_range(
        &self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        None
    }
    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {}
    fn replace_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        text: &str,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        // Con AltGr el remoto creería que Ctrl y Alt siguen pulsados.
        if self.held.control && self.held.alt {
            for key in [Key::Control, Key::Alt] {
                self.send(Input::Key { key, down: false });
            }
        }
        for c in text.chars().filter(|c| !c.is_control()) {
            self.tap(Key::Char(c));
        }
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        _: &str,
        _: Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }
    fn bounds_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(bounds)
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Focusable for DesktopView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DesktopView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(unknown) = &self.unknown {
            return div().size_full().child(trust_notice(unknown, cx));
        }
        let view = cx.entity();
        let measure = canvas(
            {
                let view = view.clone();
                move |bounds, _, cx| view.update(cx, |this, _| this.bounds = bounds)
            },
            move |bounds, (), window, cx| {
                let focus = view.read(cx).focus.clone();
                window.handle_input(&focus, ElementInputHandler::new(bounds, view.clone()), cx);
            },
        )
        .absolute()
        .size_full();
        let mouse = |button: MouseButton| match button {
            MouseButton::Right => Button::Right,
            MouseButton::Middle => Button::Middle,
            _ => Button::Left,
        };
        let mut surface = div()
            .id("desktop")
            .relative()
            .flex_1()
            .overflow_hidden()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .on_modifiers_changed(cx.listener(Self::on_modifiers))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, _| {
                if let Some((x, y)) = this.at(event.position) {
                    this.send(Input::Move { x, y });
                }
            }))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, _| {
                let delta = event.delta.pixel_delta(px(16.)).y;
                if delta != px(0.)
                    && let Some((x, y)) = this.at(event.position)
                {
                    this.send(Input::Wheel {
                        up: delta > px(0.),
                        x,
                        y,
                    });
                }
            }));
        for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            surface = surface
                .on_mouse_down(
                    button,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        window.focus(&this.focus, cx);
                        this.share_clipboard(cx);
                        this.click(mouse(button), true, event.position);
                    }),
                )
                .on_mouse_up(
                    button,
                    cx.listener(move |this, event: &MouseUpEvent, _, _| {
                        this.click(mouse(button), false, event.position);
                    }),
                );
        }
        let picture = self.image.clone().map(|image| {
            img(ImageSource::Render(image))
                .size_full()
                .object_fit(ObjectFit::Contain)
        });
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x000000))
            .when(self.exposed, |d| {
                d.child(
                    div()
                        .px_3()
                        .py_1()
                        .text_xs()
                        .bg(rgb(0x3a3320))
                        .text_color(rgb(0xffffff))
                        .child(
                            "VNC sin cifrar: añade «Saltar por» en el host para que viaje por SSH.",
                        ),
                )
            })
            .children(self.status.clone().map(|status| {
                div()
                    .p_3()
                    .text_sm()
                    .bg(cx.theme().popover)
                    .text_color(cx.theme().foreground)
                    .child(status)
            }))
            .child(surface.child(measure).children(picture))
    }
}
