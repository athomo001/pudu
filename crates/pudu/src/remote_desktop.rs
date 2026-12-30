//! Pestaña de escritorio remoto (RDP y VNC): pinta la imagen recibida y envía teclado y ratón.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::button::{Button as UiButton, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pudu_core::desktop::{self, Button, Input, Key, Shared};
use pudu_core::model::{Protocol, Target};
use pudu_core::net;
use pudu_core::ssh::SshError;
use tokio::sync::{mpsc, oneshot};

use crate::terminal::{
    Connected, RETRIES, RUNTIME, TrustHost, Unknown, retry_later, trust_notice, unknown_of,
};

/// Resoluciones RDP que se ofrecen; «Ajustar» usa además el tamaño de la pestaña.
const SIZES: [(u16, u16); 5] = [
    (1280, 720),
    (1366, 768),
    (1600, 900),
    (1920, 1080),
    (2560, 1440),
];

fn parse_size(text: &str) -> Option<(u16, u16)> {
    let (width, height) = text.trim().split_once('x')?;
    let size: (u16, u16) = (width.parse().ok()?, height.parse().ok()?);
    ((640..=8192).contains(&size.0) && (480..=8192).contains(&size.1)).then_some(size)
}

/// La última elegida; sin elección, 1600×900.
fn saved_size(file: Option<&Path>) -> (u16, u16) {
    file.and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|text| parse_size(&text))
        .unwrap_or((1600, 900))
}

pub struct DesktopView {
    /// Para reconectar al cambiar de resolución.
    to: Destination,
    size: (u16, u16),
    screen: Shared,
    input: mpsc::UnboundedSender<Input>,
    image: Option<Arc<RenderImage>>,
    version: u64,
    bounds: Bounds<Pixels>,
    pub focus: FocusHandle,
    held: Modifiers,
    status: Option<String>,
    unknown: Option<Unknown>,
    /// Host cuya huella guardada ya no coincide.
    changed: Option<String>,
    /// VNC sin salto SSH: imagen y teclado viajan sin cifrar.
    exposed: bool,
    /// Último texto que ambos lados ya tienen, para no devolverlo en bucle.
    shared: String,
    /// `None` hasta saber si el host responde.
    online: Option<bool>,
    attempt: u8,
    retry: Option<Task<()>>,
    /// La sesión terminó y no queda ningún intento pendiente.
    stopped: bool,
    _frames: Task<()>,
}

impl EventEmitter<TrustHost> for DesktopView {}
impl EventEmitter<Connected> for DesktopView {}

/// `route` son los saltos y, al final, el escritorio de destino.
#[derive(Clone)]
pub struct Destination {
    pub protocol: Protocol,
    pub route: Arc<Vec<Target>>,
    pub password: String,
    pub known: BTreeMap<String, String>,
    /// Dónde recordar la resolución elegida.
    pub size_file: Option<PathBuf>,
}

async fn session(
    to: Destination,
    size: (u16, u16),
    screen: Shared,
    input: mpsc::UnboundedReceiver<Input>,
) -> Result<(), SshError> {
    let Destination {
        protocol,
        route,
        password,
        known,
        ..
    } = to;
    let Some(target) = route.last() else {
        return Ok(());
    };
    if protocol == Protocol::Vnc {
        let link = net::open(&route, &known).await?;
        return desktop::vnc(link, password, screen, input).await;
    }
    let pinned = known
        .get(&format!("tls:{}:{}", target.host, target.port))
        .cloned();
    let rdp = desktop::Rdp {
        host: target.host.clone(),
        port: target.port,
        user: target.user.clone(),
        password,
        pinned,
        size,
    };
    desktop::rdp(async || net::open(&route, &known).await, rdp, screen, input).await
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
        let size = saved_size(to.size_file.as_deref());
        let keep = to.clone();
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
                            result = session(to, size, screen, commands) => Some(result),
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
                        Ok(Ok(())) => this.ended("Sesión cerrada".into(), false, cx),
                        Ok(Err(error)) => match unknown_of(&error) {
                            Some(unknown) => {
                                (this.unknown, this.status) = (Some(unknown), None);
                            }
                            None => {
                                if let SshError::KeyChanged { host, .. } = &error {
                                    this.changed = Some(host.clone());
                                }
                                // Con la sesión ya abierta, un fallo suelto es un corte.
                                let again = error.is_network()
                                    || (this.online == Some(true)
                                        && matches!(error, SshError::Command(_)));
                                this.ended(error.to_string(), again, cx);
                            }
                        },
                        Err(oneshot::error::TryRecvError::Closed) => {
                            this.ended("La conexión se interrumpió".into(), false, cx);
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
            to: keep,
            size,
            screen,
            input,
            image: None,
            version: 0,
            bounds: Bounds::default(),
            focus: cx.focus_handle(),
            held: Modifiers::default(),
            status,
            unknown: None,
            changed: None,
            exposed,
            shared: String::new(),
            online: None,
            attempt: 0,
            retry: None,
            stopped: false,
            _frames: frames,
        }
    }

    /// Guarda la resolución y vuelve a conectar; el servidor conserva la sesión.
    fn resize(&mut self, size: (u16, u16), window: &mut Window, cx: &mut Context<Self>) {
        if let Some(file) = &self.to.size_file
            && let Err(error) = std::fs::write(file, format!("{}x{}", size.0, size.1))
        {
            self.status = Some(format!("No se guardó la resolución: {error}"));
            cx.notify();
            return;
        }
        self.restart(cx);
        window.focus(&self.focus, cx);
    }

    fn restart(&mut self, cx: &mut Context<Self>) {
        if let Some(image) = self.image.take() {
            cx.drop_image(image, None);
        }
        // La pestaña guarda este foco: tiene que seguir siendo el mismo.
        let focus = self.focus.clone();
        *self = Self::new(self.to.clone(), cx);
        self.focus = focus;
        cx.notify();
    }

    pub fn protocol(&self) -> Protocol {
        self.to.protocol
    }

    /// Estado del host para la pestaña.
    pub fn online(&self) -> Option<bool> {
        self.online
    }

    /// La última imagen recibida, para la vista previa de la pestaña.
    pub fn thumbnail(&self) -> Option<Img> {
        self.image.clone().map(|image| {
            img(ImageSource::Render(image))
                .w(px(360.))
                .h(px(200.))
                .object_fit(ObjectFit::Contain)
        })
    }

    fn ended(&mut self, mut status: String, again: bool, cx: &mut Context<Self>) {
        self.online = Some(false);
        if again && self.attempt < RETRIES {
            self.attempt += 1;
            status = format!("{status} · reintentando ({}/{RETRIES})…", self.attempt);
            self.retry = Some(retry_later(cx, |this, cx| {
                let attempt = this.attempt;
                this.restart(cx);
                (this.attempt, this.online) = (attempt, Some(false));
            }));
        } else {
            self.stopped = true;
        }
        self.status = Some(status);
    }

    /// Tamaño de la pestaña, con ancho par como pide RDP.
    fn fitted(&self) -> (u16, u16) {
        let side = |v: Pixels, least: f32| f32::from(v).clamp(least, 8192.) as u16;
        let width = side(self.bounds.size.width, 640.);
        (width - width % 2, side(self.bounds.size.height, 480.))
    }

    fn resolution_bar(&self, cx: &mut Context<Self>) -> Div {
        let choice = |id: usize, label: String, on: bool| {
            let button = UiButton::new(("resolution", id)).xsmall().label(label);
            if on { button.primary() } else { button.ghost() }
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px_3()
            .py_1()
            .text_xs()
            .bg(cx.theme().popover)
            .text_color(cx.theme().muted_foreground)
            .child("Resolución")
            .children(SIZES.iter().enumerate().map(|(i, &size)| {
                choice(i, format!("{}×{}", size.0, size.1), size == self.size)
                    .on_click(cx.listener(move |this, _, window, cx| this.resize(size, window, cx)))
            }))
            .child(
                choice(SIZES.len(), "Ajustar a la ventana".into(), false).on_click(
                    cx.listener(|this, _, window, cx| this.resize(this.fitted(), window, cx)),
                ),
            )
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
        (self.online, self.attempt) = (Some(true), 0);
        cx.emit(Connected);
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
            .key_context("RemoteDesktop")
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
            // En VNC la resolución la fija el servidor.
            .when(self.to.protocol == Protocol::Rdp, |d| {
                d.child(self.resolution_bar(cx))
            })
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
            .children(self.stopped.then(|| {
                div()
                    .p_3()
                    .child(
                        UiButton::new("reconnect")
                            .label("Reintentar")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.restart(cx);
                                window.focus(&this.focus, cx);
                            })),
                    )
            }))
            .children(self.changed.clone().map(|host| {
                div().p_3().child(
                    UiButton::new("forget-key")
                        .label("Olvidar la huella guardada (si sabes por qué cambió)")
                        // Sin clave: se borra la guardada y se vuelve a preguntar.
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(TrustHost {
                                host: host.clone(),
                                key: String::new(),
                            });
                        })),
                )
            }))
            .child(surface.child(measure).children(picture))
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_size, saved_size};

    #[test]
    fn reads_only_usable_resolutions() {
        assert_eq!(parse_size("1920x1080\n"), Some((1920, 1080)));
        for bad in ["", "1920", "100x100", "99999x900", "axb"] {
            assert_eq!(parse_size(bad), None);
        }
        assert_eq!(saved_size(None), (1600, 900));
    }
}
