//! Escritorio remoto (VNC y RDP): una tarea mantiene la imagen y recibe la entrada.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ironrdp::cliprdr::CliprdrClient;
use ironrdp::cliprdr::backend::CliprdrBackend;
use ironrdp::cliprdr::pdu::{
    ClipboardFormat, ClipboardFormatId, ClipboardGeneralCapabilityFlags, FileContentsRequest,
    FileContentsResponse, FormatDataRequest, FormatDataResponse, LockDataId,
    OwnedFormatDataResponse,
};
use ironrdp::connector::connection_activation::ConnectionActivationState;
use ironrdp::connector::{self, ClientConnector, Credentials};
use ironrdp::graphics::image_processing::PixelFormat;
use ironrdp::input::{Database, MouseButton, MousePosition, Operation, Scancode, WheelRotations};
use ironrdp::pdu::rdp::server_redirection::{
    ServerRedirectionFlags, ServerRedirectionPdu, redirection_text,
};
use ironrdp::session::image::DecodedImage;
use ironrdp::session::{ActiveStage, ActiveStageBuilder, ActiveStageOutput};
use ironrdp_dvc::DrdynvcClient;
use ironrdp_egfx::client::{GraphicsPipelineClient, GraphicsPipelineHandler};
use ironrdp_tokio::{FramedWrite as _, TokioFramed};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use vnc::{VncConnector, VncEncoding, VncEvent, X11Event};

use crate::net::Link;
use crate::ssh::SshError;
use crate::tls;

/// Tope del texto que se acepta del portapapeles remoto.
const MAX_CLIPBOARD: usize = 4 * 1024 * 1024;

/// Tope de imagen: el tamaño lo dicta el servidor.
const MAX_SIDE: u16 = 8192;

/// Última imagen recibida, en BGRA.
#[derive(Default)]
pub struct Screen {
    pub width: u16,
    pub height: u16,
    pub pixels: Vec<u8>,
    /// Cambia cada vez que cambia la imagen.
    pub version: u64,
    /// Texto copiado en el equipo remoto, pendiente de pasar al portapapeles local.
    pub clipboard: Option<String>,
}

pub type Shared = Arc<Mutex<Screen>>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Char(char),
    Enter,
    Escape,
    Backspace,
    Tab,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Left,
    Up,
    Right,
    Down,
    F(u8),
    Shift,
    Control,
    Alt,
    Meta,
}

#[derive(Clone, Copy, Debug)]
pub enum Button {
    Left,
    Middle,
    Right,
}

#[derive(Debug)]
pub enum Input {
    Move {
        x: u16,
        y: u16,
    },
    Button {
        button: Button,
        down: bool,
        x: u16,
        y: u16,
    },
    Wheel {
        up: bool,
        x: u16,
        y: u16,
    },
    Key {
        key: Key,
        down: bool,
    },
    /// Portapapeles local (texto) hacia el remoto.
    Clipboard(String),
}

fn fail(error: impl std::fmt::Display) -> SshError {
    SshError::Command(error.to_string())
}

fn keysym(key: Key) -> u32 {
    match key {
        Key::Char(c) if (c as u32) < 0x100 => c as u32,
        Key::Char(c) => 0x0100_0000 | c as u32,
        Key::Enter => 0xff0d,
        Key::Escape => 0xff1b,
        Key::Backspace => 0xff08,
        Key::Tab => 0xff09,
        Key::Delete => 0xffff,
        Key::Insert => 0xff63,
        Key::Home => 0xff50,
        Key::Left => 0xff51,
        Key::Up => 0xff52,
        Key::Right => 0xff53,
        Key::Down => 0xff54,
        Key::PageUp => 0xff55,
        Key::PageDown => 0xff56,
        Key::End => 0xff57,
        Key::F(n) => 0xffbd + u32::from(n),
        Key::Shift => 0xffe1,
        Key::Control => 0xffe3,
        Key::Alt => 0xffe9,
        Key::Meta => 0xffeb,
    }
}

/// Código de teclado (conjunto 1, distribución US) y si es extendido.
fn scancode(key: Key) -> Option<(bool, u8)> {
    let row = |keys: &str, start: u8, c: char| keys.find(c).map(|i| (false, start + i as u8));
    Some(match key {
        Key::Char(' ') => (false, 0x39),
        Key::Char(c) => {
            let c = c.to_ascii_lowercase();
            return row("1234567890-=", 0x02, c)
                .or_else(|| row("qwertyuiop[]", 0x10, c))
                .or_else(|| row("asdfghjkl;'`", 0x1e, c))
                .or_else(|| row("\\zxcvbnm,./", 0x2b, c));
        }
        Key::Escape => (false, 0x01),
        Key::Backspace => (false, 0x0e),
        Key::Tab => (false, 0x0f),
        Key::Enter => (false, 0x1c),
        Key::Control => (false, 0x1d),
        Key::Shift => (false, 0x2a),
        Key::Alt => (false, 0x38),
        Key::F(n @ 1..=10) => (false, 0x3a + n),
        Key::F(11) => (false, 0x57),
        Key::F(12) => (false, 0x58),
        Key::F(_) => return None,
        Key::Home => (true, 0x47),
        Key::Up => (true, 0x48),
        Key::PageUp => (true, 0x49),
        Key::Left => (true, 0x4b),
        Key::Right => (true, 0x4d),
        Key::End => (true, 0x4f),
        Key::Down => (true, 0x50),
        Key::PageDown => (true, 0x51),
        Key::Insert => (true, 0x52),
        Key::Delete => (true, 0x53),
        Key::Meta => (true, 0x5b),
    })
}

impl Screen {
    fn resize(&mut self, width: u16, height: u16) -> Result<(), SshError> {
        if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
            return Err(fail(format!("Resolución no admitida: {width}x{height}")));
        }
        (self.width, self.height) = (width, height);
        self.pixels = vec![0; usize::from(width) * usize::from(height) * 4];
        self.version += 1;
        Ok(())
    }

    /// Copia un rectángulo BGRA recortándolo a la pantalla; `data` viene del servidor.
    fn blit(&mut self, x: u16, y: u16, width: u16, height: u16, data: &[u8]) {
        let (screen, row) = (usize::from(self.width), usize::from(width) * 4);
        if row == 0 {
            return;
        }
        let visible = screen
            .saturating_sub(usize::from(x))
            .min(usize::from(width));
        for (line, source) in data.chunks_exact(row).take(usize::from(height)).enumerate() {
            let y = usize::from(y) + line;
            if y >= usize::from(self.height) || visible == 0 {
                break;
            }
            let start = (y * screen + usize::from(x)) * 4;
            let Some(target) = self.pixels.get_mut(start..start + visible * 4) else {
                break;
            };
            target.copy_from_slice(&source[..visible * 4]);
            // El canal alfa no tiene significado en el protocolo.
            target
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .for_each(|p| p[3] = 255);
        }
        self.version += 1;
    }

    fn copy(&mut self, from: (u16, u16), to: (u16, u16), width: u16, height: u16) {
        let screen = usize::from(self.width);
        let width = usize::from(width)
            .min(screen.saturating_sub(usize::from(from.0)))
            .min(screen.saturating_sub(usize::from(to.0)));
        // Se lee todo antes de escribir: origen y destino pueden solaparse.
        let mut data = Vec::new();
        for line in 0..usize::from(height) {
            let start = ((usize::from(from.1) + line) * screen + usize::from(from.0)) * 4;
            let Some(source) = self.pixels.get(start..start + width * 4) else {
                break;
            };
            data.extend_from_slice(source);
        }
        self.blit(to.0, to.1, width as u16, height, &data);
    }
}

fn locked(screen: &Shared) -> std::sync::MutexGuard<'_, Screen> {
    screen
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Termina cuando se suelta el emisor de `input` o el servidor cierra.
pub async fn vnc(
    link: Link,
    password: String,
    screen: Shared,
    mut input: UnboundedReceiver<Input>,
) -> Result<(), SshError> {
    let Link { stream, _hops } = link;
    let client = VncConnector::new(stream)
        .set_auth_method(async move { Ok(password) })
        .add_encoding(VncEncoding::Zrle)
        .add_encoding(VncEncoding::CopyRect)
        .add_encoding(VncEncoding::Raw)
        .add_encoding(VncEncoding::DesktopSizePseudo)
        .allow_shared(true)
        .set_pixel_format(vnc::PixelFormat::bgra())
        .build()
        .map_err(fail)?
        .try_start()
        .await
        .map_err(fail)?
        .finish()
        .map_err(fail)?;
    let mut refresh = tokio::time::interval(Duration::from_millis(40));
    refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Estado de los botones tal como lo pide el protocolo.
    let mut buttons = 0u8;
    loop {
        tokio::select! {
            event = client.recv_event() => match event.map_err(fail)? {
                VncEvent::SetResolution(size) => locked(&screen).resize(size.width, size.height)?,
                VncEvent::RawImage(r, data) => {
                    locked(&screen).blit(r.x, r.y, r.width, r.height, &data);
                }
                VncEvent::Copy(to, from) => {
                    locked(&screen).copy((from.x, from.y), (to.x, to.y), to.width, to.height);
                }
                VncEvent::Text(text) => locked(&screen).clipboard = Some(text),
                VncEvent::Error(error) => return Err(fail(error)),
                _ => {}
            },
            command = input.recv() => {
                let Some(command) = command else { break };
                let mut events = Vec::new();
                let pointer = |x, y, mask| X11Event::PointerEvent((x, y, mask).into());
                match command {
                    Input::Move { x, y } => events.push(pointer(x, y, buttons)),
                    Input::Button { button, down, x, y } => {
                        let bit = 1 << (button as u8);
                        buttons = if down { buttons | bit } else { buttons & !bit };
                        events.push(pointer(x, y, buttons));
                    }
                    Input::Wheel { up, x, y } => {
                        let bit = if up { 8 } else { 16 };
                        events.push(pointer(x, y, buttons | bit));
                        events.push(pointer(x, y, buttons));
                    }
                    Input::Key { key, down } => {
                        events.push(X11Event::KeyEvent((keysym(key), down).into()));
                    }
                    Input::Clipboard(text) => events.push(X11Event::CopyText(text)),
                }
                for event in events {
                    client.input(event).await.map_err(fail)?;
                }
            }
            _ = refresh.tick() => client.input(X11Event::Refresh).await.map_err(fail)?,
        }
    }
    let _ = client.close().await;
    Ok(())
}

/// Sin Kerberos: la autenticación de red va por NTLM.
struct NoKerberos;

impl ironrdp_tokio::NetworkClient for NoKerberos {
    async fn send(
        &mut self,
        _: &connector::sspi::generator::NetworkRequest,
    ) -> connector::ConnectorResult<Vec<u8>> {
        Err(connector::general_err!("Kerberos no está disponible"))
    }
}

pub struct Rdp {
    pub host: String,
    pub port: u16,
    /// `usuario` o `DOMINIO\usuario`.
    pub user: String,
    pub password: String,
    pub pinned: Option<String>,
    pub size: (u16, u16),
}

fn rdp_config(rdp: &Rdp) -> connector::Config {
    use ironrdp::pdu::gcc::{ConnectionType, KeyboardType, RdpVersion};
    use ironrdp::pdu::rdp::capability_sets::{MajorPlatformType, RailSupportLevel};
    let (domain, username) = match rdp.user.split_once('\\') {
        Some((domain, user)) => (Some(domain.to_string()), user.to_string()),
        None => (None, rdp.user.clone()),
    };
    #[allow(deprecated)]
    connector::Config {
        credentials: Credentials::UsernamePassword {
            username,
            password: rdp.password.clone(),
        },
        domain,
        enable_tls: true,
        enable_credssp: true,
        enable_standard_rdp_security: false,
        keyboard_type: KeyboardType::IBM_ENHANCED,
        keyboard_subtype: 0,
        keyboard_layout: 0,
        keyboard_functional_keys_count: 12,
        connection_type: ConnectionType::Lan,
        ime_file_name: String::new(),
        dig_product_id: String::new(),
        desktop_size: connector::DesktopSize {
            width: rdp.size.0,
            height: rdp.size.1,
        },
        monitor_layout: None,
        bitmap: None,
        client_build: 0,
        client_name: "pudu".to_owned(),
        client_dir: "C:\\Windows\\System32\\mstscax.dll".to_owned(),
        #[cfg(windows)]
        platform: MajorPlatformType::WINDOWS,
        #[cfg(target_os = "macos")]
        platform: MajorPlatformType::MACINTOSH,
        #[cfg(not(any(windows, target_os = "macos")))]
        platform: MajorPlatformType::UNIX,
        enable_server_pointer: false,
        request_data: None,
        autologon: true,
        enable_audio_playback: false,
        enable_audio_capture: false,
        redirect_multiple_audio_devices: false,
        audio_playback_mode: None,
        compression_type: None,
        pointer_software_rendering: true,
        multitransport_flags: None,
        support_dyn_vc_gfx_protocol: true,
        rdp_version: RdpVersion::V5_PLUS,
        performance_flags: Default::default(),
        desktop_scale_factor: 0,
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: None,
        monitor_extended_layout: None,
        relative_mouse_input: false,
        hardware_id: None,
        license_cache: None,
        timezone_info: Default::default(),
        dynamic_time_zone: None,
        alternate_shell: String::new(),
        work_dir: String::new(),
        remote_application_mode: false,
        rail_support_level: RailSupportLevel::empty(),
    }
}

fn operations(command: Input, shortcut: bool) -> Vec<Operation> {
    let at = |x, y| Operation::MouseMove(MousePosition { x, y });
    match command {
        Input::Move { x, y } => vec![at(x, y)],
        Input::Button { button, down, x, y } => {
            let button = match button {
                Button::Left => MouseButton::Left,
                Button::Middle => MouseButton::Middle,
                Button::Right => MouseButton::Right,
            };
            let change = if down {
                Operation::MouseButtonPressed(button)
            } else {
                Operation::MouseButtonReleased(button)
            };
            vec![at(x, y), change]
        }
        Input::Wheel { up, x, y } => vec![
            at(x, y),
            Operation::WheelRotations(WheelRotations {
                is_vertical: true,
                rotation_units: if up { 120 } else { -120 },
            }),
        ],
        Input::Key { key, down } => {
            // El texto viaja como Unicode (vale para cualquier teclado); los atajos, como teclas.
            if let Key::Char(c) = key
                && !shortcut
            {
                return vec![if down {
                    Operation::UnicodeKeyPressed(c)
                } else {
                    Operation::UnicodeKeyReleased(c)
                }];
            }
            let Some((extended, code)) = scancode(key) else {
                return Vec::new();
            };
            let code = Scancode::from_u8(extended, code);
            vec![if down {
                Operation::KeyPressed(code)
            } else {
                Operation::KeyReleased(code)
            }]
        }
        // Va por su propio canal, no como tecla ni ratón.
        Input::Clipboard(_) => Vec::new(),
    }
}

/// Paso pendiente del canal de portapapeles; lo ejecuta el bucle de la sesión.
#[derive(Debug)]
enum Clip {
    /// Anunciar que hay texto local disponible.
    Offer,
    /// Pedir el texto que se copió en el remoto.
    Fetch,
    /// El remoto pide el texto local.
    Send(ClipboardFormatId),
}

/// Portapapeles RDP, solo texto: ni archivos ni imágenes.
struct Clipboard {
    steps: UnboundedSender<Clip>,
    screen: Shared,
}

/// Sin derivar: nada del portapapeles debe acabar en un registro.
impl std::fmt::Debug for Clipboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Clipboard")
    }
}

ironrdp::core::impl_as_any!(Clipboard);

impl Clipboard {
    fn push(&self, step: Clip) {
        // El receptor vive mientras dure la sesión.
        let _ = self.steps.send(step);
    }
}

impl CliprdrBackend for Clipboard {
    fn max_message_size(&self) -> Option<usize> {
        Some(MAX_CLIPBOARD)
    }
    fn temporary_directory(&self) -> &str {
        "."
    }
    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES
    }
    fn on_ready(&mut self) {}
    fn on_request_format_list(&mut self) {
        self.push(Clip::Offer);
    }
    fn on_process_negotiated_capabilities(&mut self, _: ClipboardGeneralCapabilityFlags) {}
    fn on_remote_copy(&mut self, formats: &[ClipboardFormat]) {
        if formats
            .iter()
            .any(|f| f.id == ClipboardFormatId::CF_UNICODETEXT)
        {
            self.push(Clip::Fetch);
        }
    }
    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        self.push(Clip::Send(request.format));
    }
    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        if !response.is_error()
            && let Ok(text) = response.to_unicode_string()
        {
            locked(&self.screen).clipboard = Some(text);
        }
    }
    fn on_file_contents_request(&mut self, _: FileContentsRequest) {}
    fn on_file_contents_response(&mut self, _: FileContentsResponse<'_>) {}
    fn on_lock(&mut self, _: LockDataId) {}
    fn on_unlock(&mut self, _: LockDataId) {}
}

/// Canal gráfico (EGFX): el escritorio remoto de GNOME corta la sesión sin él.
struct Graphics;

impl GraphicsPipelineHandler for Graphics {}

/// Ejecuta un paso del portapapeles y devuelve la trama a enviar, si la hay.
fn clipboard_frame(
    stage: &mut ActiveStage,
    step: Clip,
    local: &str,
) -> Result<Option<Vec<u8>>, SshError> {
    let Some(channel) = stage.get_svc_processor_mut::<CliprdrClient>() else {
        return Ok(None);
    };
    let messages = match step {
        Clip::Offer => {
            channel.initiate_copy(&[ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)])
        }
        Clip::Fetch => channel.initiate_paste(ClipboardFormatId::CF_UNICODETEXT),
        Clip::Send(format) => {
            let response = if format == ClipboardFormatId::CF_UNICODETEXT {
                OwnedFormatDataResponse::new_unicode_string(local)
            } else {
                OwnedFormatDataResponse::new_error()
            };
            channel.submit_format_data(response)
        }
    };
    let messages = messages.map_err(|e| fail(format!("portapapeles: {e}")))?;
    stage
        .process_svc_processor_messages(messages)
        .map(Some)
        .map_err(|e| fail(e.report()))
}

/// Texto UTF-16LE de una redirección, sin el nulo final.
fn utf16_text(bytes: &[u8]) -> Result<String, SshError> {
    let units = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| u16::from_le_bytes(*b));
    char::decode_utf16(units.take_while(|&unit| unit != 0))
        .collect::<Result<_, _>>()
        .map_err(fail)
}

/// Aplica a la siguiente conexión lo que pide el servidor: credenciales de un
/// solo uso y la ficha que la lleva a su sesión.
fn redirected(
    mut config: connector::Config,
    to: &ServerRedirectionPdu,
    address: std::net::SocketAddr,
) -> Result<ClientConnector, SshError> {
    let encrypted = to
        .flags
        .contains(ServerRedirectionFlags::PASSWORD_IS_PK_ENCRYPTED);
    if let Credentials::UsernamePassword { username, password } = &mut config.credentials {
        if let Some(name) = &to.username {
            *username = redirection_text(name).map_err(fail)?;
        }
        if let Some(secret) = to.password.as_ref().filter(|_| !encrypted) {
            *password = utf16_text(secret)?;
        }
    }
    if let Some(domain) = &to.domain {
        config.domain = Some(redirection_text(domain).map_err(fail)?).filter(|d| !d.is_empty());
    }
    let mut sequence = ClientConnector::new(config, address);
    if let Some(token) = &to.load_balance_info {
        let token = String::from_utf8_lossy(token);
        sequence =
            sequence.with_load_balance_info(token.trim_end_matches(['\r', '\n', '\0']).to_string());
    }
    if encrypted {
        let (Some(guid), Some(secret)) = (&to.redirection_guid, &to.password) else {
            return Err(fail("La redirección del servidor llegó incompleta"));
        };
        sequence = sequence.with_rdstls_redirection(guid.clone(), secret.clone());
    }
    Ok(sequence)
}

/// `open` abre un enlace nuevo: el servidor puede pedir que se vuelva a conectar,
/// como hace el inicio de sesión remoto de GNOME.
pub async fn rdp(
    mut open: impl AsyncFnMut() -> Result<Link, SshError>,
    rdp: Rdp,
    screen: Shared,
    mut input: UnboundedReceiver<Input>,
) -> Result<(), SshError> {
    let mut redirection = None;
    // GNOME redirige dos veces (pantalla de acceso y sesión); el tope corta bucles.
    for _ in 0..5 {
        let link = open().await?;
        // shortcut: se vuelve siempre al mismo destino; un broker que mande a otro
        // equipo necesitaría abrir el enlace hacia `target_net_address`.
        redirection = session(link, &rdp, redirection.as_deref(), &screen, &mut input).await?;
        if redirection.is_none() {
            return Ok(());
        }
    }
    Err(fail("El servidor redirigió la conexión demasiadas veces"))
}

/// Una conexión RDP. `Some` si el servidor pide continuar en otra.
async fn session(
    link: Link,
    rdp: &Rdp,
    redirection: Option<&ServerRedirectionPdu>,
    screen: &Shared,
    input: &mut UnboundedReceiver<Input>,
) -> Result<Option<Box<ServerRedirectionPdu>>, SshError> {
    tls::init();
    let Link { stream, _hops } = link;
    let mut framed = TokioFramed::new(stream);
    let client_address = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
    let mut sequence = match redirection {
        Some(to) => redirected(rdp_config(rdp), to, client_address)?,
        None => ClientConnector::new(rdp_config(rdp), client_address),
    };
    let (steps, mut pending) = tokio::sync::mpsc::unbounded_channel();
    sequence.attach_static_channel(CliprdrClient::new(Box::new(Clipboard {
        steps,
        screen: screen.clone(),
    })));
    // Sin decodificador H.264: el servidor usa los códecs que no lo necesitan.
    let graphics = GraphicsPipelineClient::new(Box::new(Graphics), None);
    sequence.attach_static_channel(DrdynvcClient::new().with_dynamic_channel(graphics));
    let upgrade = ironrdp_tokio::connect_begin(&mut framed, &mut sequence)
        .await
        .map_err(|e| fail(e.report()))?;
    let stream = framed.into_inner_no_leftover();

    let endpoint = format!("{}:{}", rdp.host, rdp.port);
    let rejected = tls::Rejected::default();
    let accept: ironrdp_tls::CertificateValidationCallback = {
        let (rejected, pinned) = (rejected.clone(), rdp.pinned.clone());
        Arc::new(move |cert: &[u8], endpoint: &str, _: &str| {
            tls::check_pin(endpoint, pinned.as_deref(), cert, &rejected)
        })
    };
    let (stream, certificate) =
        ironrdp_tls::upgrade_with_certificate_validation_callback_for_endpoint(
            stream, &rdp.host, &endpoint, accept,
        )
        .await
        .map_err(|e| tls::reason(&rejected, e))?;
    let upgraded = ironrdp_tokio::mark_as_upgraded(upgrade, &mut sequence);
    let public_key = ironrdp_tls::extract_tls_server_public_key(&certificate)
        .ok_or_else(|| fail("El certificado del servidor no tiene clave pública"))?
        .to_vec();
    let mut framed = TokioFramed::new(stream);
    let connected = ironrdp_tokio::connect_finalize(
        upgraded,
        sequence,
        &mut framed,
        &mut NoKerberos,
        rdp.host.clone().into(),
        public_key,
        None,
    )
    .await
    .map_err(|e| fail(e.report()))?;
    let connected = match connected {
        connector::ConnectionOutcome::Redirected(next) => return Ok(Some(next)),
        other => other.into_connected().map_err(|e| fail(e.report()))?,
    };

    let size = connected.desktop_size;
    let mut image = DecodedImage::new(PixelFormat::RgbA32, size.width, size.height);
    locked(screen).resize(size.width, size.height)?;
    let activation = connected.activation_factory.clone();
    let mut stage = ActiveStageBuilder {
        static_channels: connected.static_channels,
        user_channel_id: connected.user_channel_id,
        io_channel_id: connected.io_channel_id,
        message_channel_id: connected.message_channel_id,
        share_id: connected.share_id,
        compression_type: connected.compression_type,
        enable_server_pointer: connected.enable_server_pointer,
        pointer_software_rendering: connected.pointer_software_rendering,
    }
    .build();
    let mut state = Database::new();
    // Teclas Control, Alt o Meta pulsadas.
    let mut modifiers: Vec<Key> = Vec::new();
    // Último texto local ofrecido al remoto.
    let mut local = String::new();
    loop {
        let outputs = tokio::select! {
            Some(step) = pending.recv() => {
                if let Some(frame) = clipboard_frame(&mut stage, step, &local)? {
                    framed.write_all(&frame).await.map_err(fail)?;
                }
                continue;
            }
            pdu = framed.read_pdu() => {
                let (action, payload) = pdu.map_err(fail)?;
                stage
                    .process(&mut image, action, &payload, None)
                    .map_err(|e| fail(e.report()))?
            }
            command = input.recv() => {
                let Some(command) = command else { return Ok(None) };
                if let Input::Clipboard(text) = command {
                    // Windows espera CRLF.
                    local = text.replace("\r\n", "\n").replace('\n', "\r\n");
                    let ready = stage
                        .get_svc_processor::<CliprdrClient>()
                        .is_some_and(CliprdrClient::is_ready);
                    // Si el canal aún se inicia, se ofrecerá cuando lo pida.
                    if ready
                        && let Some(frame) = clipboard_frame(&mut stage, Clip::Offer, &local)?
                    {
                        framed.write_all(&frame).await.map_err(fail)?;
                    }
                    continue;
                }
                if let Input::Key { key: key @ (Key::Control | Key::Alt | Key::Meta), down } = command {
                    modifiers.retain(|m| *m != key);
                    if down {
                        modifiers.push(key);
                    }
                }
                let events = state.apply(operations(command, !modifiers.is_empty()));
                stage
                    .process_fastpath_input(&mut image, &events)
                    .map_err(|e| fail(e.report()))?
            }
        };
        for output in outputs {
            match output {
                ActiveStageOutput::ResponseFrame(frame) => {
                    framed.write_all(&frame).await.map_err(fail)?;
                }
                ActiveStageOutput::GraphicsUpdate(region) => {
                    // El canal gráfico puede cambiar el tamaño por su cuenta.
                    {
                        let mut screen = locked(screen);
                        if (screen.width, screen.height) != (image.width(), image.height()) {
                            screen.resize(image.width(), image.height())?;
                        }
                    }
                    let width = usize::from(image.width());
                    let columns = usize::from(region.left)..=usize::from(region.right);
                    let mut data = Vec::new();
                    for y in usize::from(region.top)..=usize::from(region.bottom) {
                        let start = (y * width + columns.start()) * 4;
                        let end = (y * width + columns.end() + 1) * 4;
                        let Some(line) = image.data().get(start..end) else {
                            break;
                        };
                        for p in line.as_chunks::<4>().0 {
                            data.extend_from_slice(&[p[2], p[1], p[0], 255]);
                        }
                    }
                    let columns = region.right.saturating_sub(region.left) + 1;
                    let rows = region.bottom.saturating_sub(region.top) + 1;
                    locked(screen).blit(region.left, region.top, columns, rows, &data);
                }
                ActiveStageOutput::Terminate(reason) => {
                    return Err(SshError::Closed(format!(
                        "El servidor cerró la sesión: {reason}"
                    )));
                }
                ActiveStageOutput::ServerRedirection(next) if !next.is_informational() => {
                    return Ok(Some(next));
                }
                ActiveStageOutput::DeactivateAll => {
                    // Windows renegocia la sesión (inicio de sesión, cambio de resolución).
                    let mut reactivation = activation.create();
                    let mut buffer = ironrdp::core::WriteBuf::new();
                    let (size, share_id) = loop {
                        ironrdp_tokio::single_sequence_step(
                            &mut framed,
                            &mut reactivation,
                            &mut buffer,
                        )
                        .await
                        .map_err(|e| fail(e.report()))?;
                        match reactivation.connection_activation_state() {
                            ConnectionActivationState::Finalized {
                                desktop_size,
                                share_id,
                                ..
                            } => break (desktop_size, share_id),
                            ConnectionActivationState::Redirected { redirection } => {
                                return Ok(Some(redirection));
                            }
                            _ => {}
                        }
                    };
                    stage.set_share_id(share_id);
                    image = DecodedImage::new(PixelFormat::RgbA32, size.width, size.height);
                    locked(screen).resize(size.width, size.height)?;
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirection_password_is_utf16_without_the_null() {
        assert_eq!(utf16_text(b"a\0b\0\0\0x\0").ok().as_deref(), Some("ab"));
        assert!(utf16_text(&[0, 0xd8, 0, 0]).is_err());
    }

    /// Servidor VNC mínimo (sin contraseña): comprueba el portapapeles en los dos sentidos.
    #[tokio::test]
    async fn vnc_clipboard_travels_both_ways() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            socket.write_all(b"RFB 003.008\n").await.unwrap();
            socket.read_exact(&mut [0; 12]).await.unwrap();
            // Un tipo de seguridad: ninguno. Después, resultado correcto.
            socket.write_all(&[1, 1]).await.unwrap();
            socket.read_u8().await.unwrap();
            socket.write_u32(0).await.unwrap();
            socket.read_u8().await.unwrap();
            // 2x2, formato de píxel cualquiera (el cliente impone el suyo) y nombre vacío.
            let mut init = vec![0, 2, 0, 2, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0];
            init.extend([0; 7]);
            socket.write_all(&init).await.unwrap();
            socket.write_all(&[3, 0, 0, 0, 0, 0, 0, 6]).await.unwrap();
            socket.write_all(b"remoto").await.unwrap();
            let mut seen = Vec::new();
            let mut chunk = [0; 256];
            while !seen.windows(5).any(|w| w == b"local") {
                let read = socket.read(&mut chunk).await.unwrap();
                assert!(read > 0, "el cliente cerró antes de enviar");
                seen.extend_from_slice(&chunk[..read]);
            }
        };
        let route = [crate::model::Target {
            host: "127.0.0.1".into(),
            port,
            user: String::new(),
            secret: None,
            key_file: None,
        }];
        let screen = Shared::default();
        let (input, commands) = tokio::sync::mpsc::unbounded_channel();
        let client = async {
            let link = crate::net::open(&route, &Default::default()).await.unwrap();
            vnc(link, String::new(), screen.clone(), commands).await
        };
        // Al recibir el texto del servidor, el usuario copia algo aquí.
        let user = async {
            while locked(&screen).clipboard.as_deref() != Some("remoto") {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            input.send(Input::Clipboard("local".into())).unwrap();
            std::future::pending::<()>().await
        };
        let limit = Duration::from_secs(5);
        tokio::time::timeout(limit, async {
            tokio::select! {
                ended = client => panic!("el cliente terminó: {ended:?}"),
                () = user => {}
                () = server => {}
            }
        })
        .await
        .expect("el texto no viajó en los dos sentidos");
    }

    #[test]
    fn server_rectangles_cannot_escape_the_screen() {
        let mut screen = Screen::default();
        screen.resize(4, 2).unwrap();
        screen.blit(3, 1, 4, 4, &[7; 64]);
        assert_eq!(&screen.pixels[28..], [7, 7, 7, 255]);
        screen.copy((3, 1), (0, 0), 9, 9);
        assert_eq!(&screen.pixels[..4], [7, 7, 7, 255]);
        screen.blit(9, 9, 2, 2, &[1; 16]);
        assert!(screen.resize(0, 5).is_err());
        assert_eq!(keysym(Key::F(1)), 0xffbe);
        assert_eq!(scancode(Key::Char('z')), Some((false, 0x2c)));
    }
}
