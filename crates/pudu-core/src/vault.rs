//! Vault cifrado, un archivo por vault.
//!
//! Formato v1 (provisional hasta aprobar P0-04). Una clave de datos aleatoria cifra el contenido
//! y va envuelta por una KEK; cambiar de modo de apertura solo vuelve a envolver esa clave.
//!
//! `PUDU | versión | modo | sal(16) | nonce(24) | clave envuelta(48) | nonce(24) | datos`
//!
//! XChaCha20-Poly1305 en ambas capas; Argon2id (64 MiB, t=3, p=1) para la contraseña.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use zeroize::Zeroizing;

use crate::model::Data;

const MAGIC: &[u8] = b"PUDU";
const FORMAT: u8 = 1;
const SALT: usize = 16;
const NONCE: usize = 24;
const WRAPPED: usize = 32 + 16;
const PREFIX: usize = 4 + 1 + 1 + SALT;
const HEADER: usize = PREFIX + NONCE + WRAPPED;

type Key = Zeroizing<[u8; 32]>;

#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error("contraseña incorrecta o vault dañado")]
    WrongKey,
    #[error("el archivo no es un vault de Pudu o está dañado")]
    Corrupt,
    #[error("versión de vault no soportada: {0}")]
    Version(u8),
    #[error("este vault se abre con otro modo de protección")]
    Mode,
    #[error("la contraseña no puede estar vacía")]
    EmptyPassword,
    #[error("no se pudo cifrar o derivar la clave")]
    Crypto,
    #[error("almacén de credenciales del sistema: {0}")]
    Keystore(String),
    #[error("el archivo cambió en otro equipo; se recargó y hay que repetir el cambio")]
    Changed,
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Cómo se abre el vault (SDD §6). El bloqueo por inactividad es política de la interfaz.
pub enum Unlock<'a> {
    Password(&'a str),
    /// Clave aleatoria guardada en el almacén de credenciales del sistema.
    OsKey(&'a [u8; 32]),
}

impl Unlock<'_> {
    fn mode(&self) -> u8 {
        match self {
            Unlock::Password(_) => 1,
            Unlock::OsKey(_) => 0,
        }
    }

    fn kek(&self, salt: &[u8]) -> Result<Key, VaultError> {
        match self {
            Unlock::OsKey(key) => Ok(Zeroizing::new(**key)),
            Unlock::Password("") => Err(VaultError::EmptyPassword),
            Unlock::Password(password) => {
                let params =
                    Params::new(64 * 1024, 3, 1, Some(32)).map_err(|_| VaultError::Crypto)?;
                let mut key = Zeroizing::new([0u8; 32]);
                Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
                    .hash_password_into(password.as_bytes(), salt, &mut *key)
                    .map_err(|_| VaultError::Crypto)?;
                Ok(key)
            }
        }
    }
}

/// Indica si el vault pide contraseña, sin abrirlo.
pub fn needs_password(path: &Path) -> Result<bool, VaultError> {
    let bytes = fs::read(path)?;
    check_header(&bytes)?;
    Ok(bytes[5] == 1)
}

fn check_header(bytes: &[u8]) -> Result<(), VaultError> {
    if bytes.len() < HEADER + NONCE || !bytes.starts_with(MAGIC) {
        return Err(VaultError::Corrupt);
    }
    match bytes[4] {
        FORMAT => Ok(()),
        other => Err(VaultError::Version(other)),
    }
}

/// Vault desbloqueado. Soltarlo borra la clave de memoria.
pub struct Vault {
    path: PathBuf,
    header: Vec<u8>,
    key: Key,
    /// Nonce de lo último leído o escrito: si el del archivo es otro, lo escribió alguien más.
    seen: [u8; NONCE],
    pub data: Data,
}

impl Vault {
    pub fn create(path: PathBuf, unlock: Unlock, data: Data) -> Result<Self, VaultError> {
        if path.exists() {
            return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists).into());
        }
        let key: Key = Zeroizing::new(random()?);
        let header = wrap(&key, unlock)?;
        let mut vault = Vault {
            path,
            header,
            key,
            seen: [0; NONCE],
            data,
        };
        vault.save()?;
        Ok(vault)
    }

    pub fn open(path: PathBuf, unlock: Unlock) -> Result<Self, VaultError> {
        let bytes = fs::read(&path)?;
        check_header(&bytes)?;
        if bytes[5] != unlock.mode() {
            return Err(VaultError::Mode);
        }
        let kek = unlock.kek(&bytes[6..PREFIX])?;
        let key_bytes = Zeroizing::new(decrypt(
            &kek,
            &bytes[PREFIX..PREFIX + NONCE],
            &bytes[PREFIX + NONCE..HEADER],
            &bytes[..PREFIX],
        )?);
        let mut key: Key = Zeroizing::new([0; 32]);
        if key_bytes.len() != key.len() {
            return Err(VaultError::Corrupt);
        }
        key.copy_from_slice(&key_bytes);
        let plain = Zeroizing::new(decrypt(
            &key,
            &bytes[HEADER..HEADER + NONCE],
            &bytes[HEADER + NONCE..],
            &bytes[..HEADER],
        )?);
        let data = serde_json::from_slice(&plain).map_err(|_| VaultError::Corrupt)?;
        let mut seen = [0; NONCE];
        seen.copy_from_slice(&bytes[HEADER..HEADER + NONCE]);
        Ok(Vault {
            path,
            header: bytes[..HEADER].to_vec(),
            key,
            seen,
            data,
        })
    }

    /// Vuelve a leer el archivo si otro equipo lo cambió (carpeta sincronizada).
    pub fn refresh(&mut self) -> Result<bool, VaultError> {
        let bytes = fs::read(&self.path)?;
        check_header(&bytes)?;
        if bytes[HEADER..HEADER + NONCE] == self.seen {
            return Ok(false);
        }
        // Falla si allá cambiaron la contraseña: hay que volver a desbloquear.
        let plain = Zeroizing::new(decrypt(
            &self.key,
            &bytes[HEADER..HEADER + NONCE],
            &bytes[HEADER + NONCE..],
            &bytes[..HEADER],
        )?);
        self.data = serde_json::from_slice(&plain).map_err(|_| VaultError::Corrupt)?;
        self.header = bytes[..HEADER].to_vec();
        self.seen.copy_from_slice(&bytes[HEADER..HEADER + NONCE]);
        Ok(true)
    }

    /// Copia protegida con `password`, sirva o no la clave de este equipo. No sobrescribe.
    pub fn export(&self, path: PathBuf, password: &str) -> Result<(), VaultError> {
        if path.exists() {
            return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists).into());
        }
        let header = wrap(&self.key, Unlock::Password(password))?;
        self.write(&path, &header).map(drop)
    }

    /// Escritura atómica: temporal, `sync_all` y rename. No pisa lo que escribió otro equipo.
    pub fn save(&mut self) -> Result<(), VaultError> {
        match fs::read(&self.path) {
            Ok(bytes)
                if bytes.len() >= HEADER + NONCE && bytes[HEADER..HEADER + NONCE] != self.seen =>
            {
                return Err(VaultError::Changed);
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        self.seen = self.write(&self.path, &self.header)?;
        Ok(())
    }

    fn write(&self, path: &Path, header: &[u8]) -> Result<[u8; NONCE], VaultError> {
        let plain =
            Zeroizing::new(serde_json::to_vec(&self.data).map_err(|_| VaultError::Corrupt)?);
        let nonce: [u8; NONCE] = random()?;
        let body = encrypt(&self.key, &nonce, &plain, header)?;
        let tmp = path.with_extension("tmp");
        let mut file = fs::File::create(&tmp)?;
        for part in [header, &nonce, &body] {
            file.write_all(part)?;
        }
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        Ok(nonce)
    }

    /// Cambia contraseña o modo sin recifrar la clave de datos.
    pub fn rekey(&mut self, unlock: Unlock) -> Result<(), VaultError> {
        let old = std::mem::replace(&mut self.header, wrap(&self.key, unlock)?);
        self.save().inspect_err(|_| self.header = old)
    }
}

fn wrap(key: &Key, unlock: Unlock) -> Result<Vec<u8>, VaultError> {
    let salt: [u8; SALT] = random()?;
    let nonce: [u8; NONCE] = random()?;
    let mut header = [MAGIC, &[FORMAT, unlock.mode()], &salt].concat();
    let wrapped = encrypt(&unlock.kek(&salt)?, &nonce, &**key, &header)?;
    header.extend_from_slice(&nonce);
    header.extend_from_slice(&wrapped);
    Ok(header)
}

fn random<const N: usize>() -> Result<[u8; N], VaultError> {
    let mut out = [0; N];
    getrandom::fill(&mut out).map_err(|_| VaultError::Crypto)?;
    Ok(out)
}

fn encrypt(key: &Key, nonce: &[u8], msg: &[u8], aad: &[u8]) -> Result<Vec<u8>, VaultError> {
    let nonce = XNonce::try_from(nonce).map_err(|_| VaultError::Crypto)?;
    XChaCha20Poly1305::new_from_slice(&**key)
        .map_err(|_| VaultError::Crypto)?
        .encrypt(&nonce, Payload { msg, aad })
        .map_err(|_| VaultError::Crypto)
}

fn decrypt(key: &Key, nonce: &[u8], msg: &[u8], aad: &[u8]) -> Result<Vec<u8>, VaultError> {
    let nonce = XNonce::try_from(nonce).map_err(|_| VaultError::Corrupt)?;
    XChaCha20Poly1305::new_from_slice(&**key)
        .map_err(|_| VaultError::Crypto)?
        .decrypt(&nonce, Payload { msg, aad })
        .map_err(|_| VaultError::WrongKey)
}

/// Clave del modo "sin contraseña": la lee del almacén del sistema o la crea.
pub fn os_key() -> Result<Zeroizing<[u8; 32]>, VaultError> {
    let fail = |e: keyring::v1::Error| VaultError::Keystore(e.to_string());
    let entry = keyring::v1::Entry::new("pudu", "vault-key").map_err(fail)?;
    let mut key = Zeroizing::new([0u8; 32]);
    match entry.get_secret() {
        Ok(secret) => {
            let secret = Zeroizing::new(secret);
            if secret.len() != key.len() {
                return Err(VaultError::Keystore(
                    "clave guardada con tamaño inválido".into(),
                ));
            }
            key.copy_from_slice(&secret);
        }
        // Solo "no existe" crea una clave: con cualquier otro error se perdería la anterior.
        Err(keyring::v1::Error::NoEntry) => {
            *key = random()?;
            entry.set_secret(&*key).map_err(fail)?;
        }
        Err(e) => return Err(fail(e)),
    }
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Profile;

    fn data() -> Data {
        let mut data = Data {
            name: "Cliente A".into(),
            ..Data::default()
        };
        data.profiles.push(Profile {
            id: 1,
            name: "produccion".into(),
            host: "10.9.8.7".into(),
            ..Profile::default()
        });
        data
    }

    #[test]
    fn roundtrip_without_plaintext_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pudu");
        Vault::create(path.clone(), Unlock::Password("correcta"), data()).unwrap();
        let bytes = fs::read(&path).unwrap();
        for needle in ["Cliente A", "produccion", "10.9.8.7"] {
            assert!(
                !bytes.windows(needle.len()).any(|w| w == needle.as_bytes()),
                "{needle}"
            );
        }
        let vault = Vault::open(path.clone(), Unlock::Password("correcta")).unwrap();
        assert_eq!(vault.data.profiles[0].host, "10.9.8.7");
        assert!(needs_password(&path).unwrap());
        assert!(matches!(
            Vault::open(path.clone(), Unlock::Password("otra")),
            Err(VaultError::WrongKey)
        ));
        assert!(
            Vault::create(path, Unlock::Password("x"), data()).is_err(),
            "no sobrescribe"
        );
    }

    #[test]
    fn rekey_switches_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pudu");
        let mut vault = Vault::create(path.clone(), Unlock::OsKey(&[7; 32]), data()).unwrap();
        assert!(!needs_password(&path).unwrap());
        assert!(matches!(
            vault.rekey(Unlock::Password("")),
            Err(VaultError::EmptyPassword)
        ));
        vault.rekey(Unlock::Password("nueva")).unwrap();
        assert!(matches!(
            Vault::open(path.clone(), Unlock::OsKey(&[7; 32])),
            Err(VaultError::Mode)
        ));
        assert_eq!(
            Vault::open(path, Unlock::Password("nueva"))
                .unwrap()
                .data
                .name,
            "Cliente A"
        );
    }

    #[test]
    fn export_and_foreign_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pudu");
        let mut mine = Vault::create(path.clone(), Unlock::OsKey(&[7; 32]), data()).unwrap();
        let copy = dir.path().join("copia.pudu");
        mine.export(copy.clone(), "portable").unwrap();
        assert!(mine.export(copy.clone(), "portable").is_err());
        let opened = Vault::open(copy, Unlock::Password("portable")).unwrap();
        assert_eq!(opened.data.name, "Cliente A");
        let mut other = Vault::open(path, Unlock::OsKey(&[7; 32])).unwrap();
        other.data.name = "Otro equipo".into();
        other.save().unwrap();
        assert!(matches!(mine.save(), Err(VaultError::Changed)));
        assert!(mine.refresh().unwrap());
        assert_eq!(mine.data.name, "Otro equipo");
        mine.save().unwrap();
    }

    #[test]
    fn tampering_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pudu");
        Vault::create(path.clone(), Unlock::OsKey(&[1; 32]), data()).unwrap();
        let good = fs::read(&path).unwrap();
        for index in [6, PREFIX + 1, HEADER + 1, good.len() - 1] {
            let mut bad = good.clone();
            bad[index] ^= 1;
            fs::write(&path, bad).unwrap();
            assert!(
                Vault::open(path.clone(), Unlock::OsKey(&[1; 32])).is_err(),
                "byte {index}"
            );
        }
        fs::write(&path, &good[..20]).unwrap();
        assert!(matches!(needs_password(&path), Err(VaultError::Corrupt)));
    }
}
