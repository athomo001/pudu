//! Actualizaciones desde GitHub Releases: buscar, descargar, verificar e instalar.

use std::io::{Error, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};

const LATEST: &str = "https://api.github.com/repos/athomo001/pudu/releases/latest";

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    /// `sha256:…`, calculado por GitHub al subir el archivo.
    digest: Option<String>,
}

/// Cómo está instalada esta copia; decide qué archivo del release sirve.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Msi,
    Portable,
    AppImage,
    Deb,
    Rpm,
}

impl Kind {
    /// `None` si el release no trae nada para este equipo.
    pub fn current() -> Option<Self> {
        if !cfg!(target_arch = "x86_64") {
            None
        } else if cfg!(windows) {
            // El MSI instala `pudu.exe`; el portable conserva el nombre con versión.
            let exe = std::env::current_exe().ok()?;
            Some(match exe.file_name()?.eq_ignore_ascii_case("pudu.exe") {
                true => Self::Msi,
                false => Self::Portable,
            })
        } else if !cfg!(target_os = "linux") {
            None
        } else if std::env::var_os("APPIMAGE").is_some() {
            Some(Self::AppImage)
        } else if Path::new("/etc/debian_version").exists() {
            Some(Self::Deb)
        } else {
            Some(Self::Rpm)
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            Self::Msi => "-x64.msi",
            Self::Portable => "-x64.exe",
            Self::AppImage => "-x86_64.AppImage",
            Self::Deb => "-amd64.deb",
            Self::Rpm => "-x86_64.rpm",
        }
    }
}

/// Una versión nueva ya descargada y verificada.
#[derive(Clone, Debug)]
pub struct Ready {
    pub version: String,
    pub path: PathBuf,
    kind: Kind,
    sha256: String,
}

/// Qué hacer tras lanzar la instalación.
#[derive(Debug, PartialEq)]
pub enum Next {
    /// La app debe cerrarse.
    Quit,
    /// El instalador del sistema sigue por su cuenta.
    Reopen,
}

fn numbers(version: &str) -> Option<[u64; 3]> {
    let mut parts = version.split('.').map(|p| p.parse().ok());
    let found = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(found)
}

/// El archivo que corresponde, solo si la versión publicada es mayor que `current`.
fn pick<'a>(release: &'a Release, current: &str, kind: Kind) -> Option<(String, &'a Asset)> {
    let version = release.tag_name.strip_prefix('v')?;
    if numbers(version)? <= numbers(current)? {
        return None;
    }
    // Nombre exacto: nada del servidor decide dónde se escribe.
    let name = format!("pudu-{version}{}", kind.suffix());
    let asset = release.assets.iter().find(|a| a.name == name)?;
    Some((version.into(), asset))
}

fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn matches(path: &Path, sha256: &str) -> bool {
    std::fs::read(path).is_ok_and(|bytes| hash(&bytes) == sha256)
}

async fn get(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, String> {
    let fail = |e: reqwest::Error| e.to_string();
    let response = client.get(url).send().await.map_err(fail)?;
    let response = response.error_for_status().map_err(fail)?;
    Ok(response.bytes().await.map_err(fail)?.into())
}

/// Busca el último release y deja el archivo en `folder`. `None`: ya está al día.
pub async fn check(folder: PathBuf, current: &str, kind: Kind) -> Result<Option<Ready>, String> {
    let tls = crate::tls::config("api.github.com:443", None, Default::default())
        .map_err(|e| e.to_string())?;
    let client = reqwest::Client::builder()
        .use_preconfigured_tls(tls)
        .https_only(true)
        .user_agent("pudu")
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(600))
        .build()
        .map_err(|e| e.to_string())?;
    let release: Release =
        serde_json::from_slice(&get(&client, LATEST).await?).map_err(|e| e.to_string())?;
    let Some((version, asset)) = pick(&release, current, kind) else {
        return Ok(None);
    };
    let sha256 = asset
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
        .ok_or("El release no publica la huella del archivo")?
        .to_string();
    let path = folder.join(&asset.name);
    if !matches(&path, &sha256) {
        let bytes = get(&client, &asset.browser_download_url).await?;
        if hash(&bytes) != sha256 {
            return Err("La descarga no coincide con la huella publicada".into());
        }
        store(&folder, &path, &bytes).map_err(|e| e.to_string())?;
    }
    Ok(Some(Ready {
        version,
        path,
        kind,
        sha256,
    }))
}

/// Reemplaza lo que hubiera: los instaladores anteriores ya no sirven.
fn store(folder: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let _ = std::fs::remove_dir_all(folder);
    std::fs::create_dir_all(folder)?;
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    file.write_all(bytes)?;
    file.persist(path)?;
    Ok(())
}

impl Ready {
    pub fn install(&self) -> std::io::Result<Next> {
        // Se vuelve a comprobar: pudo cambiar en disco desde la descarga.
        if !matches(&self.path, &self.sha256) {
            return Err(Error::other("el archivo descargado cambió o ya no está"));
        }
        match self.kind {
            Kind::Msi => {
                let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
                Command::new(Path::new(&root).join("System32\\msiexec.exe"))
                    .arg("/i")
                    .arg(&self.path)
                    .spawn()?;
            }
            Kind::Portable => {
                let exe = std::env::current_exe()?;
                let old = exe.with_extension("old");
                // Windows deja renombrar un ejecutable en marcha, no sobrescribirlo.
                std::fs::rename(&exe, &old)?;
                if let Err(error) = std::fs::copy(&self.path, &exe) {
                    std::fs::rename(&old, &exe)?;
                    return Err(error);
                }
                Command::new(exe).spawn()?;
            }
            Kind::AppImage => {
                let target = std::env::var_os("APPIMAGE")
                    .map(PathBuf::from)
                    .ok_or_else(|| Error::other("no se sabe dónde está el AppImage"))?;
                let new = target.with_extension("new");
                std::fs::copy(&self.path, &new)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755))?;
                }
                std::fs::rename(&new, &target)?;
                Command::new(target).spawn()?;
            }
            // Instalar un paquete pide permisos de administrador: lo hace el sistema.
            Kind::Deb | Kind::Rpm => {
                Command::new("xdg-open").arg(&self.path).spawn()?;
                return Ok(Next::Reopen);
            }
        }
        Ok(Next::Quit)
    }
}

/// Borra el ejecutable que dejó una actualización del portable.
pub fn clean_up() {
    if cfg!(windows)
        && let Ok(exe) = std::env::current_exe()
    {
        // Si no existe o aún está en uso, se reintenta en el próximo arranque.
        let _ = std::fs::remove_file(exe.with_extension("old"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_only_a_newer_matching_file() {
        let release: Release = serde_json::from_str(
            r#"{"tag_name":"v0.1.10","assets":[
                {"name":"pudu-0.1.10-x64.msi","browser_download_url":"u","digest":null}]}"#,
        )
        .unwrap();
        let found = |current, kind| pick(&release, current, kind).map(|(v, _)| v);
        assert_eq!(found("0.1.9", Kind::Msi).as_deref(), Some("0.1.10"));
        assert_eq!(found("0.1.10", Kind::Msi), None);
        assert_eq!(found("0.2.0", Kind::Msi), None);
        assert_eq!(found("0.1.9", Kind::Deb), None);
        assert_eq!(numbers("1.2"), None);
    }

    #[test]
    fn refuses_to_install_a_changed_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x");
        std::fs::write(&path, "otro").unwrap();
        let ready = Ready {
            version: "9.9.9".into(),
            path,
            kind: Kind::Msi,
            sha256: hash(b"original"),
        };
        assert!(ready.install().is_err());
    }
}
