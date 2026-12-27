//! Teclas de control hacia bytes de terminal (xterm). El texto imprimible llega por el IME.

pub struct Mods {
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
}

/// `None` = no es una tecla de control; la maneja el método de entrada.
pub fn encode(key: &str, mods: Mods, app_cursor: bool) -> Option<Vec<u8>> {
    let modifier = 1 + u8::from(mods.shift) + 2 * u8::from(mods.alt) + 4 * u8::from(mods.control);
    // Flechas, Inicio y Fin: SS3 en modo aplicación, CSI con parámetro si hay modificadores.
    let cursor = |last: char| match (modifier, app_cursor) {
        (1, true) => format!("\x1bO{last}"),
        (1, false) => format!("\x1b[{last}"),
        _ => format!("\x1b[1;{modifier}{last}"),
    };
    let tilde = |code: u8| match modifier {
        1 => format!("\x1b[{code}~"),
        _ => format!("\x1b[{code};{modifier}~"),
    };
    let function = |last: char| match modifier {
        1 => format!("\x1bO{last}"),
        _ => format!("\x1b[1;{modifier}{last}"),
    };
    let text = match key {
        "enter" => "\r".into(),
        "backspace" if mods.control => "\x08".into(),
        "backspace" => "\x7f".into(),
        "tab" if mods.shift => "\x1b[Z".into(),
        "tab" => "\t".into(),
        "escape" => "\x1b".into(),
        "up" => cursor('A'),
        "down" => cursor('B'),
        "right" => cursor('C'),
        "left" => cursor('D'),
        "home" => cursor('H'),
        "end" => cursor('F'),
        "insert" => tilde(2),
        "delete" => tilde(3),
        "pageup" => tilde(5),
        "pagedown" => tilde(6),
        "f1" => function('P'),
        "f2" => function('Q'),
        "f3" => function('R'),
        "f4" => function('S'),
        "f5" => tilde(15),
        "f6" => tilde(17),
        "f7" => tilde(18),
        "f8" => tilde(19),
        "f9" => tilde(20),
        "f10" => tilde(21),
        "f11" => tilde(23),
        "f12" => tilde(24),
        _ => {
            // AltGr llega como Ctrl+Alt: es texto, no un atajo.
            if mods.control && mods.alt {
                return None;
            }
            let byte = match key {
                "space" if mods.control => 0,
                "space" if mods.alt => b' ',
                _ => {
                    let &[c] = key.as_bytes() else { return None };
                    match c {
                        b'a'..=b'z' | b'[' | b'\\' | b']' if mods.control => c & 0x1f,
                        _ if mods.alt => c,
                        _ => return None,
                    }
                }
            };
            return Some(if mods.alt {
                vec![0x1b, byte]
            } else {
                vec![byte]
            });
        }
    };
    Some(text.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(key: &str, control: bool, alt: bool, app: bool) -> Option<Vec<u8>> {
        encode(
            key,
            Mods {
                control,
                alt,
                shift: false,
            },
            app,
        )
    }

    #[test]
    fn encodes_terminal_keys() {
        assert_eq!(send("c", true, false, false), Some(vec![3]));
        assert_eq!(send("b", false, true, false), Some(b"\x1bb".to_vec()));
        assert_eq!(send("up", false, false, true), Some(b"\x1bOA".to_vec()));
        assert_eq!(send("left", true, false, true), Some(b"\x1b[1;5D".to_vec()));
        assert_eq!(
            send("delete", false, false, false),
            Some(b"\x1b[3~".to_vec())
        );
        assert_eq!(
            send("a", false, false, false),
            None,
            "texto normal va por el IME"
        );
        assert_eq!(send("q", true, true, false), None, "AltGr es texto");
    }
}
