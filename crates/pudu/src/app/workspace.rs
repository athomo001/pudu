//! Divisiones de la terminal, pestañas que se restauran, sesiones tmux y sistema del host.

use std::path::{Path, PathBuf};

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pudu_core::model::Id;

use super::{Panel, Pudu};

const PANES: usize = 4;

#[derive(Default)]
pub(super) struct Workspace {
    /// Pestañas que se muestran a la vez.
    split: Vec<EntityId>,
    stacked: bool,
    /// Líneas guardadas, para no reescribir sin cambios.
    saved: String,
    /// Vaults ya restaurados desde que se desbloquearon.
    restored: Vec<PathBuf>,
}

impl Workspace {
    pub(super) fn locked(&mut self, vault: &Path) {
        self.restored.retain(|path| path != vault);
    }
}

/// Una línea por pestaña: `ruta del vault \t perfil (0 = local) \t unida a la división`.
fn parse(line: &str) -> Option<(PathBuf, Id, bool)> {
    let mut fields = line.split('\t');
    let path = PathBuf::from(fields.next()?);
    let id = fields.next()?.parse().ok()?;
    Some((path, id, fields.next() == Some("1")))
}

/// Nombre, iniciales, color y logotipo de cada sistema conocido. Sin logotipo, las iniciales.
pub(super) fn distro(os: &str) -> Option<(&'static str, &'static str, u32, Option<&'static str>)> {
    Some(match os {
        "ubuntu" => ("Ubuntu", "Ub", 0xc7420c, Some("distros/ubuntu.svg")),
        "debian" => ("Debian", "De", 0xa80030, Some("distros/debian.svg")),
        "fedora" => ("Fedora", "Fe", 0x3c6eb4, Some("distros/fedora.svg")),
        "centos" => ("CentOS", "Ce", 0x262577, Some("distros/centos.svg")),
        "rhel" => ("Red Hat", "RH", 0xb30000, Some("distros/redhat.svg")),
        "rocky" => ("Rocky", "Ro", 0x0f7a54, Some("distros/rockylinux.svg")),
        "almalinux" => ("AlmaLinux", "Al", 0x0b4a8f, Some("distros/almalinux.svg")),
        "alpine" => ("Alpine", "Ap", 0x0d597f, Some("distros/alpinelinux.svg")),
        "arch" => ("Arch", "Ar", 0x1270a8, Some("distros/archlinux.svg")),
        "manjaro" => ("Manjaro", "Mj", 0x1f7a45, Some("distros/manjaro.svg")),
        "endeavouros" => (
            "EndeavourOS",
            "En",
            0x6b3fa0,
            Some("distros/endeavouros.svg"),
        ),
        "artix" => ("Artix", "Ax", 0x0a6e8f, Some("distros/artixlinux.svg")),
        "gentoo" => ("Gentoo", "Ge", 0x54487a, Some("distros/gentoo.svg")),
        "nixos" => ("NixOS", "Nx", 0x38619c, Some("distros/nixos.svg")),
        "void" => ("Void", "Vd", 0x3f6b52, Some("distros/voidlinux.svg")),
        "slackware" => ("Slackware", "Sl", 0x2f3b8f, Some("distros/slackware.svg")),
        "kali" => ("Kali", "Ka", 0x1f5c8b, Some("distros/kalilinux.svg")),
        "parrot" => ("Parrot", "Pa", 0x00707a, Some("distros/parrotsecurity.svg")),
        "linuxmint" => ("Linux Mint", "Mi", 0x3f7a2a, Some("distros/linuxmint.svg")),
        "pop" => ("Pop!_OS", "Po", 0x0f6f7a, Some("distros/popos.svg")),
        "elementary" => ("elementary", "El", 0x2a6fb0, Some("distros/elementary.svg")),
        "zorin" => ("Zorin", "Zo", 0x0f6cb6, Some("distros/zorin.svg")),
        "mx" => ("MX Linux", "MX", 0x333f4a, Some("distros/mxlinux.svg")),
        "deepin" => ("deepin", "Dp", 0x0067b0, Some("distros/deepin.svg")),
        "raspbian" => ("Raspberry", "Rp", 0x9b1b46, Some("distros/raspberrypi.svg")),
        "amzn" => ("Amazon Linux", "Am", 0x8a5200, None),
        "ol" => ("Oracle", "Or", 0x9c2a1c, None),
        "proxmox" => ("Proxmox", "Px", 0xa85600, Some("distros/proxmox.svg")),
        "pbs" => (
            "Proxmox Backup",
            "PB",
            0xa85600,
            Some("distros/proxmox.svg"),
        ),
        "truenas" => ("TrueNAS", "TN", 0x0a6c99, Some("distros/truenas.svg")),
        "openmediavault" => (
            "OpenMediaVault",
            "OM",
            0x3a6ea5,
            Some("distros/openmediavault.svg"),
        ),
        "unraid" => ("Unraid", "Un", 0xb4400f, Some("distros/unraid.svg")),
        "synology" => ("Synology", "Sy", 0x3d3d3f, Some("distros/synology.svg")),
        "qnap" => ("QNAP", "QN", 0x0b6f8a, Some("distros/qnap.svg")),
        "openwrt" => ("OpenWrt", "OW", 0x00759a, Some("distros/openwrt.svg")),
        "pfsense" => ("pfSense", "pf", 0x212f6b, Some("distros/pfsense.svg")),
        "opnsense" => ("OPNsense", "OP", 0xb4400f, Some("distros/opnsense.svg")),
        "freebsd" => ("FreeBSD", "BS", 0x8f1d14, Some("distros/freebsd.svg")),
        "openbsd" => ("OpenBSD", "OB", 0x8a6d00, Some("distros/openbsd.svg")),
        "macos" => ("macOS", "ma", 0x3a3a3c, Some("distros/apple.svg")),
        "esxi" => ("VMware ESXi", "Es", 0x4a5a66, Some("distros/vmware.svg")),
        "windows" => ("Windows", "Wi", 0x0067b8, None),
        "linux" => ("Linux", "Li", 0x4a4a4a, Some("distros/linux.svg")),
        "qradar" => ("IBM QRadar", "QR", 0x0f62fe, Some("distros/ibm.svg")),
        "zabbix" => ("Zabbix", "Zb", 0xd40000, None),
        "wazuh" => ("Wazuh", "Wz", 0x00608f, None),
        "splunk" => ("Splunk", "Sp", 0x2f6b2f, Some("distros/splunk.svg")),
        "graylog" => ("Graylog", "Gl", 0xb4261a, Some("distros/graylog.svg")),
        "gitlab" => ("GitLab", "GL", 0xc4410e, Some("distros/gitlab.svg")),
        "elasticsearch" => (
            "Elasticsearch",
            "Es",
            0x00736b,
            Some("distros/elasticsearch.svg"),
        ),
        "grafana" => ("Grafana", "Gf", 0xb85c00, Some("distros/grafana.svg")),
        "kubernetes" => ("Kubernetes", "K8", 0x2f62c9, Some("distros/kubernetes.svg")),
        "k3s" => ("k3s", "k3", 0x8a6500, Some("distros/k3s.svg")),
        "rancher" => (
            "RKE2 (Rancher)",
            "Rk",
            0x0b63a6,
            Some("distros/rancher.svg"),
        ),
        "mikrotik" => ("MikroTik", "MT", 0x293239, Some("distros/mikrotik.svg")),
        "cisco" => ("Cisco", "Ci", 0x0a6a93, Some("distros/cisco.svg")),
        "fortinet" => ("Fortinet", "Ft", 0xb81f14, Some("distros/fortinet.svg")),
        "paloalto" => (
            "Palo Alto",
            "PA",
            0xb8420f,
            Some("distros/paloaltonetworks.svg"),
        ),
        "junos" => (
            "Juniper",
            "Jn",
            0x2f6b3a,
            Some("distros/junipernetworks.svg"),
        ),
        "huawei" => ("Huawei", "Hw", 0xb3001b, Some("distros/huawei.svg")),
        "comware" => ("HPE Comware", "HP", 0x017a5c, Some("distros/hp.svg")),
        "arista" => ("Arista", "Ar", 0x1d4f91, None),
        "generic" => ("Equipo", "", 0x4a4a4a, None),
        "sles" => return distro("opensuse"),
        os if os.starts_with("opensuse") => ("SUSE", "Su", 0x3f7d20, Some("distros/opensuse.svg")),
        _ => return None,
    })
}

impl Pudu {
    fn restore_enabled(&self) -> bool {
        self.dir
            .as_ref()
            .is_some_and(|d| !d.join("restore-off").exists())
    }

    pub(super) fn save_workspace(&mut self) {
        let Some(file) = self.dir.as_ref().map(|d| d.join("workspace")) else {
            return;
        };
        let mut lines: Vec<String> = self
            .tabs
            .iter()
            .filter(|t| t.terminal.is_some())
            // La conexión rápida no tiene perfil y su credencial no se guarda.
            .filter(|t| t.profile.is_some() || t.route.is_none())
            .map(|t| {
                let joined = u8::from(self.workspace.split.contains(&t.id()));
                let id = t.profile.unwrap_or(0);
                format!("{}\t{id}\t{joined}", t.vault.display())
            })
            .collect();
        // Lo de un vault todavía bloqueado se conserva tal cual.
        let old = std::fs::read_to_string(&file).unwrap_or_default();
        let locked = |path: &Path| {
            self.vaults
                .iter()
                .any(|v| v.path == path && v.open.is_none())
        };
        lines.extend(
            old.lines()
                .filter(|l| parse(l).is_some_and(|(path, ..)| locked(&path)))
                .map(str::to_string),
        );
        let text = lines.join("\n");
        if text != self.workspace.saved {
            match std::fs::write(file, &text) {
                Ok(()) => self.workspace.saved = text,
                Err(e) => self.message = Some(format!("No se guardaron las pestañas: {e}")),
            }
        }
    }

    /// Reabre las pestañas de los vaults recién abiertos.
    pub(super) fn restore_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.restore_enabled() {
            return;
        }
        let Some(text) = self
            .dir
            .as_ref()
            .and_then(|d| std::fs::read_to_string(d.join("workspace")).ok())
        else {
            return;
        };
        let (current, panel_was_hosts) = (self.current, matches!(self.panel, Panel::Hosts));
        for index in 0..self.vaults.len() {
            let path = self.vaults[index].path.clone();
            if self.vaults[index].open.is_none() || self.workspace.restored.contains(&path) {
                continue;
            }
            self.workspace.restored.push(path.clone());
            self.current = index;
            for (vault, id, joined) in text.lines().filter_map(parse) {
                if vault != path {
                    continue;
                }
                let before = self.tabs.len();
                if id == 0 {
                    self.open_terminal(None, None, window, cx);
                } else {
                    self.connect(id, window, cx);
                }
                if joined
                    && self.tabs.len() > before
                    && let Some(tab) = self.tabs.last()
                {
                    self.workspace.split.push(tab.id());
                }
            }
        }
        self.current = current;
        // Se vuelve a la pestaña del vault visible, si quedó alguna.
        let visible = self.vaults.get(current).map(|v| v.path.clone());
        let tab = self
            .tabs
            .iter()
            .find(|t| Some(&t.vault) == visible.as_ref());
        if panel_was_hosts {
            self.panel = tab.map_or(Panel::Hosts, |t| Panel::Terminal(t.id()));
        }
    }

    /// `pudu-N` con el menor número libre entre las pestañas abiertas del mismo host.
    pub(super) fn tmux_name(&self, profile: Option<Id>) -> Option<String> {
        let id = profile?;
        let vault = self.current_vault()?;
        if !vault.data.profile(id)?.persistent {
            return None;
        }
        let path = &self.vaults[self.current].path;
        let open = self
            .tabs
            .iter()
            .filter(|t| t.profile == Some(id) && &t.vault == path)
            .count();
        Some(format!("pudu-{}", open + 1))
    }

    pub(super) fn remember_os(&mut self, vault: &Path, profile: Option<Id>, os: String) {
        let Some(id) = profile else { return };
        let known = self
            .current_vault()
            .and_then(|v| v.data.profile(id))
            .is_some_and(|p| p.os == os);
        if known
            || self
                .vaults
                .get(self.current)
                .is_none_or(|v| v.path != vault)
        {
            return;
        }
        self.edit(|data| {
            if let Some(profile) = data.profiles.iter_mut().find(|p| p.id == id) {
                profile.os = os;
            }
        });
    }

    /// Repite la sesión activa en un panel nuevo, al lado o debajo.
    fn split_active(&mut self, stacked: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab() else { return };
        let (id, profile, route, title) =
            (tab.id(), tab.profile, tab.route.clone(), tab.title.clone());
        let shown = self.visible_panes(id);
        if shown.len() >= PANES {
            return self.fail("Como máximo cuatro paneles", cx);
        }
        let before = self.tabs.len();
        match (profile, route) {
            (Some(profile), Some(_)) => self.connect(profile, window, cx),
            (_, route) => self.open_terminal(route.map(|route| (title, route)), None, window, cx),
        }
        if self.tabs.len() > before
            && let Some(new) = self.tabs.last()
        {
            let new = new.id();
            self.workspace.split = shown;
            self.workspace.split.push(new);
            self.workspace.stacked = stacked;
        }
    }

    /// Los paneles que acompañan a `id`, incluido él.
    fn visible_panes(&self, id: EntityId) -> Vec<EntityId> {
        let split: Vec<EntityId> = self
            .workspace
            .split
            .iter()
            .copied()
            .filter(|pane| self.tabs.iter().any(|t| t.id() == *pane))
            .collect();
        if split.contains(&id) { split } else { vec![id] }
    }

    pub(super) fn split_buttons(&self, cx: &mut Context<Self>) -> Vec<Button> {
        let button = |id: &'static str, label: &'static str, stacked: bool| {
            Button::new(id).ghost().small().label(label).on_click(
                cx.listener(move |this, _, window, cx| this.split_active(stacked, window, cx)),
            )
        };
        let mut buttons = vec![
            button("split-right", "Dividir ⬌", false),
            button("split-down", "Dividir ⬍", true),
        ];
        let grouped = self
            .active_tab()
            .is_some_and(|t| self.visible_panes(t.id()).len() > 1);
        if grouped {
            buttons.push(
                Button::new("unsplit")
                    .ghost()
                    .small()
                    .label("Juntar")
                    .tooltip("Volver a una sola vista; las pestañas siguen abiertas")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.workspace.split.clear();
                        cx.notify();
                    })),
            );
        }
        buttons
    }

    pub(super) fn panes(&self, view: AnyView, cx: &mut Context<Self>) -> AnyElement {
        let Panel::Terminal(active) = self.panel else {
            return view.into_any_element();
        };
        let shown = self.visible_panes(active);
        if shown.len() < 2 {
            return div()
                .flex_1()
                .overflow_hidden()
                .child(view)
                .into_any_element();
        }
        let panes = shown.into_iter().filter_map(|id| {
            let tab = self.tabs.iter().find(|t| t.id() == id)?;
            let focus = tab.focus.clone();
            Some(
                div()
                    .flex()
                    .flex_1()
                    .overflow_hidden()
                    .border_1()
                    .border_color(if id == active {
                        cx.theme().primary
                    } else {
                        cx.theme().border
                    })
                    // Las herramientas y la barra de estado siguen al panel donde se hace clic.
                    .capture_any_mouse_down(cx.listener(move |this, _, window, cx| {
                        if !matches!(this.panel, Panel::Terminal(open) if open == id) {
                            window.focus(&focus, cx);
                            this.panel = Panel::Terminal(id);
                            this.load_notes(window, cx);
                            cx.notify();
                        }
                    }))
                    .child(tab.view.clone()),
            )
        });
        div()
            .flex()
            .flex_1()
            .overflow_hidden()
            .when(self.workspace.stacked, |d| d.flex_col())
            .children(panes)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    // Sin `super::*`: traería el `#[test]` de GPUI.
    use super::{PathBuf, distro, parse};

    #[test]
    fn workspace_lines_and_distros() {
        assert_eq!(
            parse("C:\\v\\a.pudu\t7\t1"),
            Some((PathBuf::from("C:\\v\\a.pudu"), 7, true))
        );
        assert_eq!(parse("sin campos"), None);
        assert_eq!(distro("opensuse-leap").map(|d| d.0), Some("SUSE"));
        assert!(distro("").is_none());
        for os in [
            "mikrotik",
            "cisco",
            "fortinet",
            "paloalto",
            "generic",
            "proxmox",
            "pbs",
            "qradar",
            "wazuh",
            "zabbix",
            "k3s",
            "kubernetes",
            "esxi",
        ] {
            assert!(distro(os).is_some(), "{os}");
        }
    }
}
