//! Ajustes, respaldos, carpeta sincronizada y pantalla de carga.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::component::ActiveTheme;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::Input;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pudu_core::vault::{self, Vault};

use super::{Panel, Pudu, Slot};
use crate::brand::{VARIANTS, pudu_variant};

/// Días de respaldo automático que se conservan.
const KEPT: usize = 7;

#[derive(Default)]
pub(super) struct Settings {
    splash: Option<usize>,
}

pub(super) fn vault_files(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(folder)?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|e| e == "pudu"))
        .collect();
    paths.sort();
    Ok(paths)
}

pub(super) fn sync_folder(dir: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(dir.join("sync-folder")).ok()?;
    Some(PathBuf::from(text.trim())).filter(|p| !p.as_os_str().is_empty())
}

/// Una copia cifrada por día de los vaults, en `backups/AAAA…`; solo quedan las últimas.
pub(super) fn back_up(dir: &Path, vaults: &[PathBuf]) -> io::Result<()> {
    let day = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        / 86_400;
    let root = dir.join("backups");
    let today = root.join(format!("{day:08}"));
    if vaults.is_empty() || today.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(&today)?;
    for vault in vaults {
        if let Some(name) = vault.file_name() {
            std::fs::copy(vault, today.join(name))?;
        }
    }
    let mut days: Vec<PathBuf> = std::fs::read_dir(&root)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    days.sort();
    let extra = days.len().saturating_sub(KEPT);
    for old in days.into_iter().take(extra) {
        std::fs::remove_dir_all(old)?;
    }
    Ok(())
}

/// Nombre que no pisa nada en `folder`.
fn unused(folder: &Path) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    folder.join(format!("{:032x}.pudu", stamp.as_nanos()))
}

impl Pudu {
    /// Un pudú distinto en cada arranque, sin repetir hasta haberlos visto todos.
    pub(super) fn start_splash(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = &self.dir else { return };
        if dir.join("splash-off").exists() {
            return;
        }
        let counter = dir.join("splash-next");
        let next: usize = std::fs::read_to_string(&counter)
            .ok()
            .and_then(|t| t.trim().parse().ok())
            .unwrap_or(0);
        // Si no se puede escribir, se repite el pudú: no merece un aviso.
        let _ = std::fs::write(counter, ((next + 1) % VARIANTS).to_string());
        self.settings.splash = Some(next);
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(900))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.settings.splash = None;
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn splash(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        const PHRASES: [&str; 4] = [
            "Despertando al pudú…",
            "Ordenando las llaves…",
            "Olfateando servidores…",
            "Cruzando el bosque…",
        ];
        let variant = self.settings.splash?;
        Some(
            div()
                .id("splash")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_4()
                .bg(cx.theme().background)
                .occlude()
                .child(pudu_variant(10., variant))
                .child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child(PHRASES[variant % PHRASES.len()]),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.settings.splash = None;
                    cx.notify();
                })),
        )
    }

    /// Un ajuste activado por defecto se apaga creando el archivo `name`.
    pub(super) fn switch(&self, name: &'static str, label: &str, cx: &mut Context<Self>) -> Button {
        let on = self.dir.as_ref().is_some_and(|d| !d.join(name).exists());
        Button::new(name)
            .map(|b| if on { b.primary() } else { b.outline() })
            .label(format!("{label}: {}", if on { "sí" } else { "no" }))
            .on_click(cx.listener(move |this, _, _, cx| {
                let Some(file) = this.dir.as_ref().map(|d| d.join(name)) else {
                    return;
                };
                let saved = if on {
                    std::fs::write(file, "")
                } else {
                    std::fs::remove_file(file)
                };
                if let Err(error) = saved {
                    this.message = Some(format!("No se guardó el ajuste: {error}"));
                }
                cx.notify();
            }))
    }

    pub(super) fn settings_panel(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let note = |text: String| div().text_sm().text_color(muted).child(text);
        let folder = self.dir.as_deref().and_then(sync_folder);
        let needs_password = self.vaults.get(self.current).is_some_and(|v| !v.password);
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_2xl().child("Ajustes"))
            .child(self.switch("restore-off", "Restaurar pestañas al abrir", cx))
            .child(self.switch("splash-off", "Pantalla de carga", cx))
            .child(self.update_settings(cx))
            .child(div().pt_3().text_2xl().child("Respaldo"))
            .child(note(
                "Pudu guarda una copia cifrada al día, las últimas 7, en la carpeta «backups»."
                    .into(),
            ))
            .when(needs_password, |d| {
                d.child(note(
                    "Este vault no tiene contraseña: elige una para la copia exportada.".into(),
                ))
                .child(Input::new(&self.inputs.password).mask_toggle())
            })
            .child(
                Button::new("export")
                    .primary()
                    .label("Exportar este vault…")
                    .on_click(cx.listener(|this, _, window, cx| this.export_vault(window, cx))),
            )
            .child(
                Button::new("restore")
                    .outline()
                    .label("Restaurar desde un archivo…")
                    .on_click(cx.listener(|this, _, _, cx| this.restore_vault(cx))),
            )
            .child(div().pt_3().text_2xl().child("Sincronizar"))
            .child(note(
                "Elige una carpeta de OneDrive, Dropbox u otra que ya se sincronice y mueve allí \
                 el vault. En cada equipo, elige la misma carpeta."
                    .into(),
            ))
            .children(
                folder
                    .as_ref()
                    .map(|f| note(format!("Carpeta: {}", f.display()))),
            )
            .child(
                Button::new("sync-folder")
                    .outline()
                    .label("Elegir carpeta…")
                    .on_click(cx.listener(|this, _, _, cx| this.choose_sync_folder(cx))),
            )
            .when(folder.is_some(), |d| {
                d.child(
                    Button::new("sync-move")
                        .outline()
                        .label("Mover este vault a la carpeta")
                        .on_click(cx.listener(|this, _, _, cx| this.move_to_sync(cx))),
                )
            })
    }

    fn export_vault(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(slot) = self.vaults.get(self.current) else {
            return;
        };
        let (source, has_password) = (slot.path.clone(), slot.password);
        let password = Self::value(&self.inputs.password, cx);
        if !has_password && password.chars().count() < 8 {
            return self.fail("La contraseña de la copia necesita 8 caracteres o más", cx);
        }
        self.set(&self.inputs.password.clone(), "", window, cx);
        let start = directories::UserDirs::new()
            .map(|d| d.home_dir().to_path_buf())
            .unwrap_or_default();
        let picked = cx.prompt_for_new_path(&start, Some("respaldo.pudu"));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(target))) = picked.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let result = match this.vaults.iter().find(|v| v.path == source) {
                    // El diálogo ya pidió confirmar si el archivo existía.
                    Some(_) if has_password => std::fs::copy(&source, &target)
                        .map(drop)
                        .map_err(|e| e.to_string()),
                    Some(Slot {
                        open: Some(vault), ..
                    }) => vault
                        .export(target.clone(), &password)
                        .map_err(|e| e.to_string()),
                    _ => Err("El vault está bloqueado".into()),
                };
                this.message = Some(match result {
                    Ok(()) => format!("Exportado a {}", target.display()),
                    Err(error) => format!("No se pudo exportar: {error}"),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Agrega como vault nuevo; nunca reemplaza uno existente.
    fn restore_vault(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Restaurar".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(source) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let Some(dir) = &this.dir else { return };
                let target = unused(&dir.join("vaults"));
                match vault::needs_password(&source) {
                    Ok(true) => match std::fs::copy(&source, &target) {
                        Ok(_) => this.add_slot(target, cx),
                        Err(e) => this.fail(format!("No se pudo restaurar: {e}"), cx),
                    },
                    // La clave de una copia sin contraseña solo está en su equipo.
                    Ok(false) => match vault::os_key()
                        .and_then(|key| Vault::open(source.clone(), vault::Unlock::OsKey(&key)))
                    {
                        Ok(opened) => match std::fs::copy(&source, &target) {
                            Ok(_) => {
                                drop(opened);
                                this.add_slot(target, cx);
                            }
                            Err(e) => this.fail(format!("No se pudo restaurar: {e}"), cx),
                        },
                        Err(e) => this.fail(format!("No se puede abrir en este equipo: {e}"), cx),
                    },
                    Err(e) => this.fail(e.to_string(), cx),
                }
            });
        })
        .detach();
    }

    /// Incorpora un vault recién copiado o encontrado; con contraseña queda bloqueado.
    fn add_slot(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let slot = vault::needs_password(&path).and_then(|password| {
            let open = if password {
                None
            } else {
                let key = vault::os_key()?;
                Some(Vault::open(path.clone(), vault::Unlock::OsKey(&key))?)
            };
            Ok(Slot {
                path: path.clone(),
                password,
                open,
            })
        });
        match slot {
            Ok(slot) => {
                self.vaults.push(slot);
                self.current = self.vaults.len() - 1;
                self.panel = Panel::Hosts;
                self.message = None;
                cx.notify();
            }
            Err(error) => self.fail(error.to_string(), cx),
        }
    }

    fn choose_sync_folder(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Usar esta carpeta".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(folder) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let Some(dir) = &this.dir else { return };
                let saved = std::fs::write(dir.join("sync-folder"), folder.display().to_string());
                let found = saved.and_then(|()| vault_files(&folder));
                match found {
                    Ok(found) => {
                        for path in found {
                            if !this.vaults.iter().any(|v| v.path == path) {
                                this.add_slot(path, cx);
                            }
                        }
                        cx.notify();
                    }
                    Err(e) => this.fail(format!("No se pudo usar la carpeta: {e}"), cx),
                }
            });
        })
        .detach();
    }

    fn move_to_sync(&mut self, cx: &mut Context<Self>) {
        let Some(folder) = self.dir.as_deref().and_then(sync_folder) else {
            return;
        };
        let Some(slot) = self.vaults.get(self.current) else {
            return;
        };
        if !slot.password {
            return self.fail(
                "Un vault sin contraseña no se abre en otro equipo: expórtalo con contraseña y \
                 restáuralo",
                cx,
            );
        }
        let source = slot.path.clone();
        if source.parent() == Some(&folder) {
            return self.fail("Este vault ya está en la carpeta", cx);
        }
        let Some(target) = source.file_name().map(|name| folder.join(name)) else {
            return;
        };
        if target.exists() {
            return self.fail("La carpeta ya tiene un vault con ese nombre", cx);
        }
        // Copiar y luego borrar: la carpeta puede estar en otro disco.
        if let Err(e) = std::fs::copy(&source, &target) {
            return self.fail(format!("No se pudo mover: {e}"), cx);
        }
        // Se vuelve a abrir desde su sitio nuevo, con la contraseña.
        let removed = std::fs::remove_file(&source);
        self.tabs.retain(|t| t.vault != source);
        self.tunnels.keep(&source, &[]);
        self.vaults.remove(self.current);
        self.current = 0;
        self.add_slot(target, cx);
        if let Err(e) = removed {
            self.fail(format!("Copiado, pero el original sigue ahí: {e}"), cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{KEPT, back_up};

    #[test]
    fn keeps_one_backup_a_day_and_prunes_old_ones() {
        let dir = std::env::temp_dir().join(format!("pudu-backup-{}", std::process::id()));
        for day in 0..KEPT {
            std::fs::create_dir_all(dir.join("backups").join(format!("{day:08}"))).unwrap();
        }
        let vault = dir.join("a.pudu");
        std::fs::write(&vault, "x").unwrap();
        back_up(&dir, std::slice::from_ref(&vault)).unwrap();
        back_up(&dir, &[vault]).unwrap();
        let days = std::fs::read_dir(dir.join("backups")).unwrap().count();
        assert_eq!(days, KEPT);
        assert!(!dir.join("backups").join("00000000").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
