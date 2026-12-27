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

/// El pudú; `pixel` entero para que los bordes queden nítidos.
pub fn pudu(pixel: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            for (y, row) in ART.iter().enumerate() {
                for (x, byte) in row.bytes().enumerate() {
                    let Some(color) = palette(byte) else { continue };
                    let origin = bounds.origin + point(px(x as f32 * pixel), px(y as f32 * pixel));
                    window.paint_quad(fill(
                        Bounds::new(origin, size(px(pixel), px(pixel))),
                        rgb(color),
                    ));
                }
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
    pub accent: usize,
}

impl Global for Appearance {}

pub fn apply_theme(appearance: Appearance, window: &mut Window, cx: &mut App) {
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
        if appearance.dark {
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

/// Iconos de los componentes más los propios de Pudu; no se embebe el catálogo entero.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<std::borrow::Cow<'static, [u8]>>> {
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
    use super::{ART, palette};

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
