//! Marca de Pudu: pixel art original y color de acento.

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;

const ART: [&str; 16] = [
    "................",
    "....a......a....",
    "....a......a....",
    ".ee.a......a.ee.",
    ".epe.bbbbbb.epe.",
    ".eeebbbbbbbbeee.",
    "..eebbbbbbbbee..",
    "...bbbbbbbbbb...",
    "...bwkbbbbwkb...",
    "...bkkbbbbkkb...",
    "...bbbllllbbb...",
    "....bllllllb....",
    "....blnnnnlb....",
    ".....llnnll.....",
    "......llll......",
    "................",
];

fn palette(pixel: u8) -> Option<u32> {
    Some(match pixel {
        b'a' => 0xe8d5b0,
        b'e' => 0x8a4a22,
        b'p' => 0xe29a86,
        b'b' => 0xb0672f,
        b'w' => 0xffffff,
        b'k' => 0x2a1a12,
        b'l' => 0xe8b684,
        b'n' => 0x3a241a,
        _ => return None,
    })
}

/// Pelaje (lomo y orejas, hocico); el primero es el de siempre.
const COATS: [(u32, u32, u32); 4] = [
    (0xb0672f, 0x8a4a22, 0xe8b684),
    (0x8c8c94, 0x62626b, 0xd6d6dc),
    (0x6b4330, 0x4e2f20, 0xc69a78),
    (0xd9a05b, 0xb07a3a, 0xf3d7ac),
];

/// Accesorios: `(fila, columna, ancho, color)` encima del dibujo.
const EXTRAS: [&[(usize, usize, usize, u32)]; 5] = [
    &[],
    // Gorro
    &[
        (3, 6, 4, 0xd9463d),
        (4, 5, 6, 0xd9463d),
        (5, 4, 8, 0xf4f1ea),
    ],
    // Bufanda
    &[
        (13, 4, 8, 0x2a9d8f),
        (14, 5, 6, 0x2a9d8f),
        (15, 9, 2, 0x2a9d8f),
    ],
    // Lentes
    &[
        (7, 4, 3, 0x1c1c22),
        (7, 9, 3, 0x1c1c22),
        (8, 7, 2, 0x1c1c22),
    ],
    // Flor
    &[
        (4, 10, 3, 0xf28ab2),
        (5, 11, 1, 0xf7d154),
        (3, 11, 1, 0xf28ab2),
    ],
];

pub const VARIANTS: usize = COATS.len() * EXTRAS.len();

/// El pudú; `pixel` entero para que los bordes queden nítidos.
pub fn pudu(pixel: f32) -> impl IntoElement {
    pudu_variant(pixel, 0)
}

pub fn pudu_variant(pixel: f32, variant: usize) -> impl IntoElement {
    let variant = variant % VARIANTS;
    let (coat, ears, muzzle) = COATS[variant % COATS.len()];
    let extras = EXTRAS[variant / COATS.len()];
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let mut paint = |x: usize, y: usize, width: usize, color: u32| {
                let origin = bounds.origin + point(px(x as f32 * pixel), px(y as f32 * pixel));
                window.paint_quad(fill(
                    Bounds::new(origin, size(px(width as f32 * pixel), px(pixel))),
                    rgb(color),
                ));
            };
            for (y, row) in ART.iter().enumerate() {
                for (x, byte) in row.bytes().enumerate() {
                    let color = match byte {
                        b'b' => Some(coat),
                        b'e' => Some(ears),
                        b'l' => Some(muzzle),
                        other => palette(other),
                    };
                    if let Some(color) = color {
                        paint(x, y, 1, color);
                    }
                }
            }
            for &(y, x, width, color) in extras {
                paint(x, y, width, color);
            }
        },
    )
    .size(px(16. * pixel))
    .flex_none()
}

/// Nombre, color y texto que va encima (con contraste AA).
pub const ACCENTS: [(&str, u32, u32); 4] = [
    ("Canela", 0xe08a45, 0x1f1005),
    ("Laguna", 0x2dd4bf, 0x04201c),
    ("Cielo", 0x60a5fa, 0x06152b),
    ("Lila", 0xb79cff, 0x170d2e),
];

/// Versiones oscuras de los mismos acentos, legibles sobre blanco.
const LIGHT_ACCENTS: [u32; ACCENTS.len()] = [0xa4551f, 0x0f766e, 0x1d4ed8, 0x6d28d9];

#[derive(Clone, Copy)]
pub struct Appearance {
    pub dark: bool,
    /// Gris intermedio; solo con `dark`.
    pub dim: bool,
    /// Seguir el claro u oscuro del sistema operativo.
    pub system: bool,
    pub accent: usize,
}

impl Global for Appearance {}

pub fn apply_theme(mut appearance: Appearance, window: &mut Window, cx: &mut App) {
    if appearance.system {
        appearance.dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
    }
    cx.set_global(appearance);
    let mode = if appearance.dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, Some(window), cx);
    let index = appearance.accent % ACCENTS.len();
    let (accent, on_accent) = if appearance.dark {
        (ACCENTS[index].1, ACCENTS[index].2)
    } else {
        (LIGHT_ACCENTS[index], 0xffffff)
    };
    // `update` propaga a los tokens que pintan los botones.
    Theme::update(cx, |theme| {
        let color = |hex: u32| -> Hsla { rgb(hex).into() };
        let c = &mut theme.colors;
        if appearance.dim {
            c.background = color(0x37322f);
            c.foreground = color(0xf2ede7);
            c.muted_foreground = color(0xbdb5ad);
            c.popover = color(0x403a36);
            c.secondary = color(0x4a433e);
            c.secondary_hover = color(0x544c46);
            c.sidebar = color(0x312d2a);
            c.title_bar = color(0x2b2725);
            c.title_bar_border = color(0x4d4640);
            c.border = color(0x544c46);
            c.input = color(0x625950);
        } else if appearance.dark {
            c.background = color(0x171412);
            c.foreground = color(0xece6df);
            c.muted_foreground = color(0x9c9188);
            c.popover = color(0x211d1a);
            c.secondary = color(0x2e2824);
            c.secondary_hover = color(0x37302b);
            c.sidebar = color(0x1d1917);
            c.title_bar = color(0x120f0e);
            c.title_bar_border = color(0x2c2622);
            c.border = color(0x332c27);
            c.input = color(0x3d352f);
        }
        (c.primary, c.button_primary, c.ring, c.caret) =
            (color(accent), color(accent), color(accent), color(accent));
        (c.primary_hover, c.button_primary_hover) =
            (color(accent).opacity(0.85), color(accent).opacity(0.85));
        (c.primary_active, c.button_primary_active) =
            (color(accent).opacity(0.7), color(accent).opacity(0.7));
        (c.primary_foreground, c.button_primary_foreground) = (color(on_accent), color(on_accent));
        theme.radius = px(8.);
        theme.radius_lg = px(12.);
    });
    window.refresh();
}

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        Activity,
        Settings,
        ArrowLeftRight,
        ArrowUp,
        ArrowLeft,
        ArrowRight,
        FolderPlus,
        Heart,
        RefreshCw,
        Braces,
        Clock,
        Container,
        Copy,
        Cpu,
        Database,
        Monitor,
        Download,
        File,
        Folder,
        FolderOpen,
        NotebookPen,
        Palette,
        PanelRight,
        Pencil,
        Eye,
        EyeOff,
        Star,
        Users,
        Upload,
        KeyRound,
        LayoutGrid,
        Lock,
        LockOpen,
        LogIn,
        Server,
        Terminal,
        Trash,
        TriangleAlert,
        X,
        Zap
    ]
);

macro_rules! logo {
    ($name:literal) => {
        (
            concat!("distros/", $name, ".svg"),
            include_bytes!(concat!("../../../assets/distros/", $name, ".svg")),
        )
    };
}

/// Logotipos de Simple Icons (archivos CC0; las marcas son de sus dueños).
const LOGOS: [(&str, &[u8]); 56] = [
    logo!("almalinux"),
    logo!("alpinelinux"),
    logo!("apple"),
    logo!("archlinux"),
    logo!("artixlinux"),
    logo!("centos"),
    logo!("cisco"),
    logo!("debian"),
    logo!("deepin"),
    logo!("elasticsearch"),
    logo!("elementary"),
    logo!("endeavouros"),
    logo!("fedora"),
    logo!("fortinet"),
    logo!("freebsd"),
    logo!("gentoo"),
    logo!("gitlab"),
    logo!("grafana"),
    logo!("graylog"),
    logo!("hp"),
    logo!("huawei"),
    logo!("ibm"),
    logo!("junipernetworks"),
    logo!("k3s"),
    logo!("kalilinux"),
    logo!("kubernetes"),
    logo!("linux"),
    logo!("linuxmint"),
    logo!("manjaro"),
    logo!("mikrotik"),
    logo!("mxlinux"),
    logo!("nixos"),
    logo!("openbsd"),
    logo!("openmediavault"),
    logo!("opensuse"),
    logo!("openwrt"),
    logo!("opnsense"),
    logo!("paloaltonetworks"),
    logo!("parrotsecurity"),
    logo!("pfsense"),
    logo!("popos"),
    logo!("proxmox"),
    logo!("qnap"),
    logo!("rancher"),
    logo!("raspberrypi"),
    logo!("redhat"),
    logo!("rockylinux"),
    logo!("slackware"),
    logo!("splunk"),
    logo!("synology"),
    logo!("truenas"),
    logo!("ubuntu"),
    logo!("unraid"),
    logo!("vmware"),
    logo!("voidlinux"),
    logo!("zorin"),
];

/// Iconos de los componentes más los propios de Pudu; no se embebe el catálogo entero.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<std::borrow::Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = LOGOS.iter().find(|(name, _)| *name == path) {
            return Ok(Some((*bytes).into()));
        }
        match ExtraIcons.load(path)? {
            Some(bytes) => Ok(Some(bytes)),
            None => gpui_kit::assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    // No `super::*`: traería el `#[test]` de GPUI.
    use super::{ART, EXTRAS, palette};

    #[test]
    fn extras_stay_inside_the_drawing() {
        for &(y, x, width, _) in EXTRAS.iter().copied().flatten() {
            assert!(y < 16 && x + width <= 16);
        }
    }

    #[test]
    fn art_is_square_and_fully_colored() {
        for row in ART {
            assert_eq!(row.len(), 16);
            assert!(
                row.bytes().all(|b| b == b'.' || palette(b).is_some()),
                "{row}"
            );
        }
    }
}
