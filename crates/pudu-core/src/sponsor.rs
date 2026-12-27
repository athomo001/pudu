//! Botón de patrocinio que se quita con un token firmado (sponsor-unlocker).
//! Es una cortesía, no una protección: la app nunca restringe nada.

use std::io::{Error, ErrorKind, Write};
use std::path::Path;

use aws_lc_rs::signature::{ED25519, UnparsedPublicKey};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};

const PUBLIC_KEY: &str = "MCowBQYDK2VwAyEA+VPIqxu6viS7CNexXWsugDLbD0Yk6FBELpgJ1kLbXgA=";
const PROJECT: &str = "pudu";
const PREFIX: &str = "PUD1";
const FILE: &str = "sponsor.json";

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Sponsor {
    pub instance_id: String,
    pub failed_attempts: u32,
    /// Segundos Unix.
    pub locked_until: u64,
    pub unlocked: bool,
}

impl Sponsor {
    /// Lee el estado; la primera vez genera el identificador de instalación y lo guarda.
    pub fn load(dir: &Path) -> std::io::Result<Self> {
        match std::fs::read(dir.join(FILE)) {
            Ok(bytes) => {
                if let Ok(state) = serde_json::from_slice::<Self>(&bytes)
                    && state.instance_id.len() == 64
                {
                    return Ok(state);
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let state = Self {
            instance_id: new_instance_id()?,
            ..Self::default()
        };
        state.save(dir)?;
        Ok(state)
    }

    fn save(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(&serde_json::to_vec(self)?)?;
        file.persist(dir.join(FILE))?;
        Ok(())
    }

    /// Tamaño del botón: crece con cada fallo, hasta 4.
    pub fn scale(&self) -> u32 {
        self.failed_attempts.min(4)
    }

    /// Aplica el token. Fallos 1 a 3 esperan 1 minuto; desde el 4.º, 48 horas.
    pub fn unlock(&mut self, dir: &Path, token: &str, now: u64) -> Result<(), String> {
        let token = token.trim();
        if token.is_empty() {
            return Err("Pega el token.".into());
        }
        if now < self.locked_until {
            // Durante la espera no se mira la firma.
            let minutes = (self.locked_until - now).div_ceil(60);
            return Err(format!("Espera {minutes} min antes de reintentar."));
        }
        let valid = verify(&public_key(), &self.instance_id, token);
        if valid {
            self.unlocked = true;
            self.failed_attempts = 0;
            self.locked_until = 0;
        } else {
            self.failed_attempts = self.failed_attempts.saturating_add(1);
            let wait = if self.failed_attempts < 4 {
                60
            } else {
                48 * 3600
            };
            self.locked_until = now + wait;
        }
        self.save(dir).map_err(|e| e.to_string())?;
        match valid {
            true => Ok(()),
            false => Err("Token no válido para esta instalación.".into()),
        }
    }
}

/// Los 32 bytes finales del DER son la clave Ed25519.
fn public_key() -> Vec<u8> {
    let der = base64::engine::general_purpose::STANDARD
        .decode(PUBLIC_KEY)
        .unwrap_or_default();
    der[der.len().saturating_sub(32)..].to_vec()
}

fn verify(key: &[u8], instance_id: &str, token: &str) -> bool {
    let Some((PREFIX, signature)) = token.split_once('.') else {
        return false;
    };
    let Ok(signature) = URL_SAFE_NO_PAD.decode(signature) else {
        return false;
    };
    UnparsedPublicKey::new(&ED25519, key)
        .verify(format!("{PROJECT}:{instance_id}").as_bytes(), &signature)
        .is_ok()
}

/// 64 caracteres `[0-9A-Za-z]` sin sesgo.
fn new_instance_id() -> std::io::Result<String> {
    const ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut id = String::new();
    let mut bytes = [0u8; 64];
    while id.len() < 64 {
        getrandom::fill(&mut bytes).map_err(|_| Error::other("sin generador aleatorio"))?;
        let chars = bytes
            .iter()
            .filter(|&&b| b < 248)
            .map(|&b| ALPHABET[usize::from(b) % 62] as char);
        id.extend(chars.take(64 - id.len()));
    }
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};

    #[test]
    fn accepts_only_its_own_signature() {
        let pair = Ed25519KeyPair::generate().unwrap();
        let key = pair.public_key().as_ref();
        let token = |prefix: &str, payload: &str| {
            format!(
                "{prefix}.{}",
                URL_SAFE_NO_PAD.encode(pair.sign(payload.as_bytes()))
            )
        };
        assert!(verify(key, "abc", &token("PUD1", "pudu:abc")));
        assert!(!verify(key, "abd", &token("PUD1", "pudu:abc")));
        assert!(!verify(key, "abc", &token("PUD1", "otro:abc")));
        assert!(!verify(key, "abc", &token("OTR1", "pudu:abc")));
        assert_eq!(public_key().len(), 32);
    }

    #[test]
    fn failures_wait_longer_and_persist() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = Sponsor::load(dir.path()).unwrap();
        assert!(state.instance_id.bytes().all(|b| b.is_ascii_alphanumeric()));
        for attempt in 1..=4 {
            let now = state.locked_until;
            assert!(state.unlock(dir.path(), "PUD1.no", now).is_err());
            assert_eq!(state.failed_attempts, attempt);
            assert_eq!(
                state.locked_until - now,
                if attempt < 4 { 60 } else { 172_800 }
            );
        }
        // Durante la espera no cuenta otro fallo.
        assert!(state.unlock(dir.path(), "PUD1.no", 0).is_err());
        let again = Sponsor::load(dir.path()).unwrap();
        assert_eq!(again.instance_id, state.instance_id);
        assert_eq!((again.failed_attempts, again.unlocked), (4, false));
    }
}
