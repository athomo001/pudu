//! Vista de terminal: `alacritty_terminal` dibujado con GPUI, con PTY local o sesión SSH.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::Side;
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term, TermMode, viewport_to_point};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Processor, StdSyncHandler};
use gpui_kit::*;
use pudu_core::model::Target;
use pudu_core::ssh::{Input, Remote, Session, SshError};
use tokio::sync::mpsc;

use crate::keys::{self, Mods};

const FONT: &str = if cfg!(windows) {
    "Consolas"
} else if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "DejaVu Sans Mono"
};
const FONT_SIZE: f32 = 14.;
const LINE_HEIGHT: f32 = 18.;
const BACKGROUND: u32 = 0x0f0d0c;
const FOREGROUND: u32 = 0xe8ecea;

/// Runtime de red; se crea con la primera conexión SSH.
pub static RUNTIME: LazyLock<std::io::Result<tokio::runtime::Runtime>> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
});

enum Update {
    Term(Event),
    UnknownHost {
        host: String,
        key: String,
        fingerprint: String,
    },
    /// Motivo y si vale la pena reintentar solo.
    Closed(Option<String>, bool),
}

/// Intentos automáticos antes de dejar el botón «Reintentar».
pub const RETRIES: u8 = 5;

pub fn retry_later<V: 'static>(
    cx: &mut Context<V>,
    again: impl FnOnce(&mut V, &mut Context<V>) + 'static,
) -> Task<()> {
    cx.spawn(async move |this, cx| {
        cx.background_executor().timer(Duration::from_secs(5)).await;
        // Falla solo si la pestaña ya se cerró.
        let _ = this.update(cx, again);
    })
}

#[derive(Clone)]
struct Dial {
    route: Arc<Vec<Target>>,
    known: Vec<(String, String)>,
    tmux: Option<String>,
}

#[derive(Clone)]
struct Proxy(mpsc::UnboundedSender<Update>);

impl EventListener for Proxy {
    fn send_event(&self, event: Event) {
        // Falla solo si la vista ya se cerró.
        let _ = self.0.send(Update::Term(event));
    }
}

enum Backend {
    Local(EventLoopSender),
    Remote(mpsc::UnboundedSender<Input>),
    Dead,
}

struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// La conexión funcionó.
pub struct Connected;

/// El usuario aceptó la huella de un host nuevo.
pub struct TrustHost {
    pub host: String,
    pub key: String,
}

pub struct TerminalView {
    term: Arc<FairMutex<Term<Proxy>>>,
    backend: Backend,
    focus: FocusHandle,
    size: (usize, usize),
    cell_width: Pixels,
    bounds: Bounds<Pixels>,
    selecting: bool,
    status: Option<String>,
    unknown: Option<(String, String, String)>,
    pub title: SharedString,
    connected: bool,
    /// Cómo volver a conectar; `None` en la terminal local.
    dial: Option<Dial>,
    /// `None` hasta saber si el host responde.
    online: Option<bool>,
    attempt: u8,
    retry: Option<Task<()>>,
    proxy: Proxy,
    _updates: Task<()>,
}

impl EventEmitter<TrustHost> for TerminalView {}
impl EventEmitter<Connected> for TerminalView {}

/// Host o certificado desconocido: nombre, clave a guardar y huella a mostrar.
pub type Unknown = (String, String, String);

pub fn unknown_of(error: &SshError) -> Option<Unknown> {
    match error {
        SshError::UnknownHost {
            host,
            fingerprint,
            key,
        } => Some((host.clone(), key.clone(), fingerprint.clone())),
        _ => None,
    }
}

/// Pide confirmar una huella antes de la primera conexión.
pub fn trust_notice<V: EventEmitter<TrustHost>>(
    (host, key, fingerprint): &Unknown,
    cx: &mut Context<V>,
) -> Div {
    let event = (host.clone(), key.clone());
    div()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .bg(rgb(0x3a3320))
        .text_color(rgb(FOREGROUND))
        .child(format!(
            "Primera conexión con {host}. Verifica la huella antes de confiar:"
        ))
        .child(div().font_family(FONT).child(fingerprint.clone()))
        .child(
            gpui_kit::component::button::Button::new("trust")
                .label("Confiar y conectar")
                .on_click(cx.listener(move |_, _, _, cx| {
                    let (host, key) = event.clone();
                    cx.emit(TrustHost { host, key });
                })),
        )
}

impl TerminalView {
    fn new(title: SharedString, cx: &mut Context<Self>) -> (Self, Proxy) {
        let (send, mut receive) = mpsc::unbounded_channel();
        let proxy = Proxy(send);
        let size = (80, 24);
        let term = Term::new(
            Config::default(),
            &Size {
                cols: size.0,
                rows: size.1,
            },
            proxy.clone(),
        );
        let updates = cx.spawn(async move |this, cx| {
            while let Some(first) = receive.recv().await {
                // Junta lo pendiente para redibujar una sola vez.
                let mut batch = vec![first];
                while batch.len() < 256 {
                    let Ok(next) = receive.try_recv() else { break };
                    batch.push(next);
                }
                let alive = this.update(cx, |this, cx| {
                    for update in batch {
                        this.apply(update, cx);
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        let view = TerminalView {
            term: Arc::new(FairMutex::new(term)),
            backend: Backend::Dead,
            focus: cx.focus_handle(),
            size,
            cell_width: px(8.),
            bounds: Bounds::default(),
            selecting: false,
            status: None,
            unknown: None,
            title,
            connected: false,
            dial: None,
            online: None,
            attempt: 0,
            retry: None,
            proxy: proxy.clone(),
            _updates: updates,
        };
        (view, proxy)
    }

    pub fn local(cx: &mut Context<Self>) -> Self {
        let (mut view, proxy) = Self::new("Terminal local".into(), cx);
        if let Err(error) = view.start_local(proxy) {
            view.status = Some(format!("No se pudo abrir la terminal local: {error}"));
        }
        view
    }

    fn start_local(&mut self, proxy: Proxy) -> std::io::Result<()> {
        tty::setup_env();
        let window = WindowSize {
            num_cols: 80,
            num_lines: 24,
            cell_width: 8,
            cell_height: 18,
        };
        let pty = tty::new(&tty::Options::default(), window, 0)?;
        let event_loop = EventLoop::new(self.term.clone(), proxy, pty, false, false)?;
        self.backend = Backend::Local(event_loop.channel());
        event_loop.spawn();
        Ok(())
    }

    /// `known` son las claves registradas en el vault para cada salto de `route`.
    pub fn ssh(
        title: SharedString,
        route: Arc<Vec<Target>>,
        known: Vec<(String, String)>,
        tmux: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (mut view, _) = Self::new(title, cx);
        view.dial = Some(Dial { route, known, tmux });
        view.connect(cx);
        view
    }

    /// Estado del host para la pestaña; `None` en la local o mientras no se sabe.
    pub fn online(&self) -> Option<bool> {
        self.dial.as_ref().and(self.online)
    }

    /// La pantalla visible como texto reducido, para la vista previa de la pestaña.
    pub fn thumbnail(&self) -> Div {
        let mut lines = vec![String::new()];
        let cols = {
            let term = self.term.lock();
            let mut last = None;
            for item in term.renderable_content().display_iter {
                if last.is_some_and(|line| line != item.point.line) {
                    lines.push(String::new());
                }
                last = Some(item.point.line);
                let flags = item.cell.flags;
                if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                    continue;
                }
                let hidden = flags.contains(Flags::HIDDEN) || item.cell.c == '\t';
                if let Some(text) = lines.last_mut() {
                    text.push(if hidden { ' ' } else { item.cell.c });
                }
            }
            term.columns()
        };
        // Que quepa el ancho completo, sin llegar a ser ilegible.
        let size = (360. / (cols as f32 * 0.55)).clamp(3., 7.);
        div()
            .w(px(360.))
            .h(px(200.))
            .overflow_hidden()
            .flex()
            .flex_col()
            .justify_end()
            .bg(rgb(BACKGROUND))
            .text_color(rgb(FOREGROUND))
            .font_family(FONT)
            .text_size(px(size))
            .line_height(px(size * 1.25))
            .children(
                lines
                    .into_iter()
                    .map(|line| div().flex_none().whitespace_nowrap().child(line)),
            )
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let Some(Dial { route, known, tmux }) = self.dial.clone() else {
            return;
        };
        self.retry = None;
        let (send, receive) = mpsc::unbounded_channel();
        let (cols, rows) = (self.size.0 as u32, self.size.1 as u32);
        let term = self.term.clone();
        let proxy = self.proxy.clone();
        match RUNTIME.as_ref() {
            Ok(runtime) => {
                self.backend = Backend::Remote(send);
                self.status = Some("Conectando…".into());
                runtime.spawn(async move {
                    let find = |host: &str| {
                        known
                            .iter()
                            .find(|(h, _)| h == host)
                            .map(|(_, k)| k.clone())
                    };
                    let connecting = Session::connect_in(&route, find, cols, rows, tmux.as_deref());
                    let closed = |e: SshError| Update::Closed(Some(e.to_string()), e.is_network());
                    let update = match connecting.await {
                        Ok(session) => {
                            let _ = proxy.0.send(Update::Term(Event::Wakeup));
                            let mut parser = Processor::<StdSyncHandler>::new();
                            let ended = session
                                .run(receive, |bytes| {
                                    parser.advance(&mut *term.lock(), bytes);
                                    proxy.send_event(Event::Wakeup);
                                })
                                .await;
                            ended.map_or_else(closed, |()| Update::Closed(None, false))
                        }
                        Err(SshError::UnknownHost {
                            host,
                            fingerprint,
                            key,
                        }) => Update::UnknownHost {
                            host,
                            key,
                            fingerprint,
                        },
                        Err(error) => closed(error),
                    };
                    let _ = proxy.0.send(update);
                });
            }
            Err(error) => self.status = Some(format!("No se pudo iniciar la red: {error}")),
        }
        cx.notify();
    }

    fn apply(&mut self, update: Update, cx: &mut Context<Self>) {
        match update {
            Update::Term(Event::Wakeup) => {
                if !self.connected {
                    cx.emit(Connected);
                    self.status = None;
                    (self.online, self.attempt) = (Some(true), 0);
                }
                self.connected = true;
            }
            Update::Term(Event::PtyWrite(text)) => self.write(text.into_bytes()),
            // Windows anuncia la ruta del shell como título: no aporta nada.
            Update::Term(Event::Title(title)) if !title.ends_with(".exe") => {
                self.title = title.into()
            }
            Update::Term(Event::Exit) => {
                self.backend = Backend::Dead;
                self.status
                    .get_or_insert_with(|| "Proceso terminado".into());
            }
            Update::Term(_) => {}
            Update::UnknownHost {
                host,
                key,
                fingerprint,
            } => {
                self.backend = Backend::Dead;
                self.status = None;
                self.unknown = Some((host, key, fingerprint));
            }
            Update::Closed(error, again) => {
                self.backend = Backend::Dead;
                if self.connected {
                    // La sesión caída pudo dejar `vim` o el ratón activados.
                    Processor::<StdSyncHandler>::new().advance(
                        &mut *self.term.lock(),
                        b"\x1b[?1049l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?2004l\x1b[?1l\x1b[?25h\x1b[0m\r\n",
                    );
                }
                (self.connected, self.online) = (false, Some(false));
                let mut status = error.unwrap_or_else(|| "Sesión cerrada".into());
                if again && self.attempt < RETRIES {
                    self.attempt += 1;
                    status = format!("{status} · reintentando ({}/{RETRIES})…", self.attempt);
                    self.retry = Some(retry_later(cx, Self::connect));
                }
                self.status = Some(status);
            }
        }
        cx.notify();
    }

    fn write(&mut self, bytes: Vec<u8>) {
        let sent = match &self.backend {
            Backend::Local(sender) => sender.send(Msg::Input(Cow::Owned(bytes))).is_ok(),
            Backend::Remote(sender) => sender.send(Input::Data(bytes)).is_ok(),
            Backend::Dead => return,
        };
        if !sent {
            self.status
                .get_or_insert_with(|| "La sesión ya no acepta datos".into());
        }
    }

    /// Conexión viva para monitor y archivos; `None` si es local o aún no conecta.
    pub fn remote(&self) -> Option<Remote> {
        match &self.backend {
            Backend::Remote(sender) if self.connected => Some(Remote::new(sender.clone())),
            _ => None,
        }
    }

    /// Inserta un comando y, si `run`, lo ejecuta.
    pub fn send_command(&mut self, command: &str, run: bool, cx: &mut Context<Self>) {
        self.paste_text(command, cx);
        if run {
            self.type_text(b"\r".to_vec(), cx);
        }
    }

    fn type_text(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        {
            let mut term = self.term.lock();
            term.selection = None;
            term.scroll_display(Scroll::Bottom);
        }
        self.write(bytes);
        cx.notify();
    }

    fn resize(&mut self, cols: usize, rows: usize) {
        if (cols, rows) == self.size {
            return;
        }
        self.size = (cols, rows);
        self.term.lock().resize(Size { cols, rows });
        match &self.backend {
            Backend::Local(sender) => {
                let size = WindowSize {
                    num_cols: cols as u16,
                    num_lines: rows as u16,
                    cell_width: f32::from(self.cell_width) as u16,
                    cell_height: LINE_HEIGHT as u16,
                };
                // Si falla, el proceso ya terminó y llegará `Exit`.
                let _ = sender.send(Msg::Resize(size));
            }
            Backend::Remote(sender) => {
                let _ = sender.send(Input::Resize {
                    cols: cols as u32,
                    rows: rows as u32,
                });
            }
            Backend::Dead => {}
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let mods = key.modifiers;
        let shortcut = if cfg!(target_os = "macos") {
            mods.platform
        } else {
            mods.control && mods.shift
        };
        // Fuera de macOS también Ctrl+V pega; sin Alt, para no pisar AltGr.
        let ctrl_v = !cfg!(target_os = "macos") && mods.control && !mods.alt;
        if shortcut && key.key == "c" {
            if let Some(text) = self.term.lock().selection_to_string() {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        } else if ((shortcut || ctrl_v) && key.key == "v") || (mods.shift && key.key == "insert") {
            self.paste_clipboard(cx);
        } else {
            let app_cursor = self.term.lock().mode().contains(TermMode::APP_CURSOR);
            let mods = Mods {
                control: mods.control,
                alt: mods.alt,
                shift: mods.shift,
            };
            let Some(bytes) = keys::encode(&key.key, mods, app_cursor) else {
                return;
            };
            self.type_text(bytes, cx);
        }
        cx.stop_propagation();
    }

    fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.paste_text(&text, cx);
        }
    }

    fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        let bytes = if bracketed {
            // Sin ESC, el portapapeles no puede cerrar el bloque y ejecutar órdenes.
            format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")).into_bytes()
        } else {
            text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
        };
        self.type_text(bytes, cx);
    }

    fn cell_at(&self, position: Point<Pixels>) -> (alacritty_terminal::index::Point, Side) {
        let x = f32::from(position.x - self.bounds.origin.x).max(0.) / f32::from(self.cell_width);
        let y = f32::from(position.y - self.bounds.origin.y).max(0.) / LINE_HEIGHT;
        let column = (x as usize).min(self.size.0 - 1);
        let line = (y as usize).min(self.size.1 - 1);
        let offset = self.term.lock().grid().display_offset();
        let point = viewport_to_point(
            offset,
            alacritty_terminal::index::Point::new(line, alacritty_terminal::index::Column(column)),
        );
        (
            point,
            if x.fract() < 0.5 {
                Side::Left
            } else {
                Side::Right
            },
        )
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        let (point, side) = self.cell_at(event.position);
        let kind = match event.click_count {
            2 => SelectionType::Semantic,
            3 => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        self.term.lock().selection = Some(Selection::new(kind, point, side));
        self.selecting = true;
        cx.notify();
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selecting || event.pressed_button != Some(MouseButton::Left) {
            self.selecting = false;
            return;
        }
        let (point, side) = self.cell_at(event.position);
        if let Some(selection) = self.term.lock().selection.as_mut() {
            selection.update(point, side);
        }
        cx.notify();
    }

    /// Soltar el ratón copia lo seleccionado; un clic sin arrastrar no toca el portapapeles.
    fn mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.selecting = false;
        let text = self.term.lock().selection_to_string();
        if let Some(text) = text.filter(|text| !text.is_empty()) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta = f32::from(event.delta.pixel_delta(px(LINE_HEIGHT)).y) / LINE_HEIGHT;
        let lines = if delta > 0. {
            delta.ceil()
        } else {
            delta.floor()
        } as i32;
        if lines == 0 {
            return;
        }
        let alternate = self
            .term
            .lock()
            .mode()
            .contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL);
        if alternate {
            // En `less` o `vim` la rueda mueve el cursor.
            let arrow: &[u8] = if lines > 0 { b"\x1bOA" } else { b"\x1bOB" };
            self.write(arrow.repeat(lines.unsigned_abs() as usize));
        } else {
            self.term.lock().scroll_display(Scroll::Delta(lines));
        }
        cx.notify();
    }

    fn paint_grid(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let base = font(FONT);
        let origin = bounds.origin;
        let cell = self.cell_width;
        let at = |line: usize, column: usize| {
            point(
                origin.x + cell * column as f32,
                origin.y + px(LINE_HEIGHT) * line as f32,
            )
        };

        // Se copia la rejilla y se suelta el candado antes de dibujar.
        let mut segments: Vec<Segment> = Vec::new();
        let mut backgrounds = Vec::new();
        let cursor = {
            let term = self.term.lock();
            let content = term.renderable_content();
            let offset = content.display_offset as i32;
            let mut new_segment = true;
            let mut last_line = usize::MAX;
            for item in content.display_iter {
                let Ok(line) = usize::try_from(item.point.line.0 + offset) else {
                    continue;
                };
                let column = item.point.column.0;
                let flags = item.cell.flags;
                if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                    continue;
                }
                let mut fg = color(item.cell.fg, content.colors);
                let mut bg = color(item.cell.bg, content.colors);
                if flags.contains(Flags::INVERSE) {
                    std::mem::swap(&mut fg, &mut bg);
                }
                if content.selection.is_some_and(|s| s.contains(item.point)) {
                    bg = 0x3d5a80;
                }
                let width = if flags.contains(Flags::WIDE_CHAR) {
                    2
                } else {
                    1
                };
                if bg != BACKGROUND {
                    backgrounds.push(fill(
                        Bounds::new(at(line, column), size(cell * width as f32, px(LINE_HEIGHT))),
                        rgb(bg),
                    ));
                }
                if line != last_line {
                    (new_segment, last_line) = (true, line);
                }
                if new_segment {
                    segments.push(Segment {
                        line,
                        column,
                        text: String::new(),
                        runs: Vec::new(),
                    });
                }
                // Un carácter ancho cierra el tramo para que el resto siga alineado.
                new_segment = width == 2;
                let Some(segment) = segments.last_mut() else {
                    continue;
                };
                let hidden = flags.contains(Flags::HIDDEN);
                let start = segment.text.len();
                segment.text.push(if hidden || item.cell.c == '\t' {
                    ' '
                } else {
                    item.cell.c
                });
                segment
                    .text
                    .extend(item.cell.zerowidth().into_iter().flatten());
                let mut font = base.clone();
                if flags.contains(Flags::BOLD) {
                    font.weight = FontWeight::BOLD;
                }
                if flags.contains(Flags::ITALIC) {
                    font.style = FontStyle::Italic;
                }
                let underline = flags
                    .intersects(Flags::ALL_UNDERLINES)
                    .then(|| UnderlineStyle {
                        thickness: px(1.),
                        ..Default::default()
                    });
                let run = TextRun {
                    len: segment.text.len() - start,
                    font,
                    color: rgb(fg).into(),
                    background_color: None,
                    underline,
                    strikethrough: flags
                        .contains(Flags::STRIKEOUT)
                        .then(|| StrikethroughStyle {
                            thickness: px(1.),
                            ..Default::default()
                        }),
                };
                match segment.runs.last_mut() {
                    Some(last)
                        if last.font == run.font
                            && last.color == run.color
                            && last.underline == run.underline
                            && last.strikethrough == run.strikethrough =>
                    {
                        last.len += run.len;
                    }
                    _ => segment.runs.push(run),
                }
            }
            (content.cursor.shape != CursorShape::Hidden)
                .then(|| usize::try_from(content.cursor.point.line.0 + offset).ok())
                .flatten()
                .map(|line| (line, content.cursor.point.column.0))
        };

        for quad in backgrounds {
            window.paint_quad(quad);
        }
        if let Some((line, column)) = cursor {
            let shape = if self.focus.is_focused(window) {
                size(cell, px(LINE_HEIGHT))
            } else {
                size(px(2.), px(LINE_HEIGHT))
            };
            window.paint_quad(fill(Bounds::new(at(line, column), shape), rgba(0x8fd3b0aa)));
        }
        for segment in segments {
            let shaped = window.text_system().shape_line(
                segment.text.into(),
                px(FONT_SIZE),
                &segment.runs,
                Some(cell),
            );
            if let Err(error) = shaped.paint(
                at(segment.line, segment.column),
                px(LINE_HEIGHT),
                TextAlign::Left,
                None,
                window,
                cx,
            ) {
                self.status
                    .get_or_insert_with(|| format!("Error al dibujar: {error}"));
            }
        }
    }
}

struct Segment {
    line: usize,
    column: usize,
    text: String,
    runs: Vec<TextRun>,
}

fn color(color: Color, overrides: &alacritty_terminal::term::color::Colors) -> u32 {
    const ANSI: [u32; 16] = [
        0x1b2124, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xd7dcda, 0x6b7674,
        0xf0838c, 0xb1d98f, 0xf5d38e, 0x7cc4ff, 0xdb95ee, 0x70d0dc, 0xffffff,
    ];
    let index = match color {
        Color::Spec(c) => return u32::from_be_bytes([0, c.r, c.g, c.b]),
        Color::Indexed(index) => usize::from(index),
        Color::Named(name) => name as usize,
    };
    if let Some(c) = overrides[index] {
        return u32::from_be_bytes([0, c.r, c.g, c.b]);
    }
    match index {
        0..16 => ANSI[index],
        16..232 => {
            let cube = index - 16;
            let level = |v: usize| if v == 0 { 0 } else { 55 + 40 * v as u32 };
            level(cube / 36) << 16 | level(cube / 6 % 6) << 8 | level(cube % 6)
        }
        232..256 => (8 + 10 * (index as u32 - 232)) * 0x010101,
        i if i == NamedColor::Background as usize => BACKGROUND,
        i if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&i) => {
            ANSI[i - NamedColor::DimBlack as usize]
        }
        _ => FOREGROUND,
    }
}

impl Drop for TerminalView {
    fn drop(&mut self) {
        // Las sesiones SSH se cierran solas al soltar el emisor.
        if let Backend::Local(sender) = &self.backend {
            let _ = sender.send(Msg::Shutdown);
        }
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// Entrada de texto del sistema: acentos, teclas muertas e IME.
impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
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
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        None
    }
    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {}
    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !text.is_empty() {
            self.type_text(text.as_bytes().to_vec(), cx);
        }
    }
    // La composición en curso no se envía; llega completa por `replace_text_in_range`.
    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        _: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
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

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let text = window.text_system();
        let font_id = text.resolve_font(&font(FONT));
        if let Ok(width) = text.ch_advance(font_id, px(FONT_SIZE)) {
            self.cell_width = width;
        }
        let view = cx.entity();
        let grid = canvas(
            {
                let view = view.clone();
                move |bounds, _, cx| {
                    view.update(cx, |this, _| {
                        this.bounds = bounds;
                        let cols =
                            (f32::from(bounds.size.width) / f32::from(this.cell_width)) as usize;
                        let rows = (f32::from(bounds.size.height) / LINE_HEIGHT) as usize;
                        this.resize(cols.max(2), rows.max(1));
                    });
                }
            },
            move |bounds, (), window, cx| {
                let focus = view.read(cx).focus.clone();
                window.handle_input(&focus, ElementInputHandler::new(bounds, view.clone()), cx);
                view.update(cx, |this, cx| this.paint_grid(bounds, window, cx));
            },
        )
        .size_full();

        let notice = self
            .unknown
            .as_ref()
            .map(|unknown| trust_notice(unknown, cx));

        let stopped = matches!(self.backend, Backend::Dead)
            && self.dial.is_some()
            && self.retry.is_none()
            && self.unknown.is_none();

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(BACKGROUND))
            .text_color(rgb(FOREGROUND))
            .children(notice)
            .children(
                self.status
                    .clone()
                    .map(|status| div().p_2().bg(rgb(0x2b3a34)).child(status)),
            )
            .children(stopped.then(|| {
                div().p_2().child(
                    gpui_kit::component::button::Button::new("reconnect")
                        .label("Reintentar")
                        .on_click(cx.listener(|this, _, window, cx| {
                            window.focus(&this.focus, cx);
                            this.attempt = 0;
                            this.connect(cx);
                        })),
                )
            }))
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .p_2()
                    .track_focus(&self.focus)
                    .key_context("Terminal")
                    .on_key_down(cx.listener(Self::on_key))
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _, window, cx| {
                            window.focus(&this.focus, cx);
                            this.paste_clipboard(cx);
                        }),
                    )
                    .on_mouse_move(cx.listener(Self::mouse_move))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
                    .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
                    .on_scroll(cx.listener(Self::scroll))
                    .child(grid),
            )
    }
}
