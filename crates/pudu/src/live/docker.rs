//! Contenedores agrupados por stack de Compose, con reiniciar, apagar y encender.

use std::collections::{BTreeMap, HashSet};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Disableable, Sizable};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pudu_core::monitor;

use super::{Live, Source, on_runtime, recall_sudo, remember_sudo};

/// Incluye los apagados, para poder encenderlos.
pub(super) const LIST: [&str; 4] = [
    "ps",
    "-a",
    "--format",
    "{{.Names}}\t{{.Image}}\t{{.Status}}\t{{.Label \"com.docker.compose.project\"}}",
];

pub(super) fn list_command(windows: bool) -> String {
    let format = LIST[3];
    if windows {
        // PowerShell 5 se come las comillas internas si no van escapadas.
        monitor::powershell(&format!(
            "docker ps -a --format '{}'",
            format.replace('"', "\\\"")
        ))
    } else {
        format!("docker ps -a --format '{format}'")
    }
}

#[derive(Default)]
pub(super) struct Stacks {
    closed: HashSet<String>,
    /// Acción que detiene algo y espera un segundo clic.
    confirm: Option<(String, Action)>,
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Restart,
    Stop,
    Start,
}

impl Action {
    fn verb(self) -> &'static str {
        match self {
            Action::Restart => "restart",
            Action::Stop => "stop",
            Action::Start => "start",
        }
    }
}

struct Container {
    name: String,
    image: String,
    status: String,
}

impl Container {
    fn running(&self) -> bool {
        self.status.starts_with("Up")
    }
}

struct Stack {
    name: String,
    /// Falso para un contenedor suelto, que va solo y con su nombre.
    compose: bool,
    containers: Vec<Container>,
}

/// Los stacks primero, por nombre; después los sueltos.
fn group(rows: &[Vec<String>]) -> Vec<Stack> {
    let mut stacks: BTreeMap<(bool, String), Vec<Container>> = BTreeMap::new();
    for row in rows {
        let [name, image, status, project @ ..] = row.as_slice() else {
            continue;
        };
        let project = project.first().filter(|p| !p.is_empty());
        let key = (project.is_none(), project.unwrap_or(name).clone());
        stacks.entry(key).or_default().push(Container {
            name: name.clone(),
            image: image.clone(),
            status: status.clone(),
        });
    }
    stacks
        .into_iter()
        .map(|((single, name), containers)| Stack {
            name,
            compose: !single,
            containers,
        })
        .collect()
}

/// Solo nombres que Docker admite: viajan dentro de una orden de shell.
fn safe(name: &str) -> bool {
    !name.starts_with('-')
        && !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
}

impl Live {
    pub(super) fn stacks(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let muted = cx.theme().muted_foreground;
        group(&self.rows)
            .into_iter()
            .enumerate()
            .map(|(index, stack)| {
                let running = stack.containers.iter().filter(|c| c.running()).count();
                let total = stack.containers.len();
                let open = !self.stacks.closed.contains(&stack.name);
                let names: Vec<String> = stack
                    .containers
                    .iter()
                    .map(|c| c.name.clone())
                    .filter(|n| safe(n))
                    .collect();
                let confirm = self
                    .stacks
                    .confirm
                    .as_ref()
                    .filter(|(name, _)| *name == stack.name)
                    .map(|(_, action)| *action);
                let button = |id: &'static str, action: Action, label: &'static str| {
                    let (name, names) = (stack.name.clone(), names.clone());
                    let asking = confirm == Some(action);
                    Button::new((id, index))
                        .xsmall()
                        .map(|b| if asking { b.primary() } else { b.ghost() })
                        .map(|b| match (asking, action) {
                            (true, _) => b.label("¿Seguro?"),
                            (false, Action::Restart) => b.icon(IconName::RotateCw),
                            (false, Action::Stop) => b.icon(IconName::Square),
                            (false, Action::Start) => b.icon(IconName::Play),
                        })
                        .tooltip(label)
                        .accessibility_label(label)
                        .disabled(self.busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if action != Action::Start && !asking {
                                this.stacks.confirm = Some((name.clone(), action));
                                cx.notify();
                            } else {
                                this.docker(action, names.clone(), cx);
                            }
                        }))
                };
                let toggle = stack.name.clone();
                let header = div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .bg(cx.theme().secondary)
                    .child(
                        div()
                            .id(("stack", index))
                            .flex()
                            .flex_1()
                            .min_w(px(0.))
                            .items_center()
                            .gap_2()
                            .overflow_hidden()
                            .cursor_pointer()
                            .child(div().w(px(10.)).child(if open { "▾" } else { "▸" }))
                            .child(
                                div()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(stack.name.clone()),
                            )
                            .when(stack.compose, |d| {
                                d.child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(format!("{running}/{total}")),
                                )
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.stacks.closed.remove(&toggle) {
                                    this.stacks.closed.insert(toggle.clone());
                                }
                                cx.notify();
                            })),
                    )
                    .when(running < total, |d| {
                        d.child(button("start", Action::Start, "Encender"))
                    })
                    .when(running > 0, |d| {
                        d.child(button("restart", Action::Restart, "Reiniciar"))
                            .child(button("stop", Action::Stop, "Apagar"))
                    });
                let containers = stack.containers.iter().filter(|_| open).map(|c| {
                    let color = if !c.running() {
                        rgb(0x64748b)
                    } else if c.status.contains("unhealthy") || c.status.contains("Restarting") {
                        rgb(0xd97706)
                    } else {
                        rgb(0x16a34a)
                    };
                    div()
                        .flex()
                        .gap_2()
                        .px_3()
                        .py_1()
                        .child(
                            div()
                                .mt_1()
                                .size(px(8.))
                                .flex_none()
                                .rounded_full()
                                .bg(color),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .overflow_hidden()
                                .child(div().truncate().text_sm().child(c.name.clone()))
                                // El estado va en texto: el color no es la única señal.
                                .child(
                                    div()
                                        .truncate()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(c.status.clone()),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(c.image.clone()),
                                ),
                        )
                });
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w_full()
                    .overflow_hidden()
                    .pb_1()
                    .child(header)
                    .children(containers)
            })
            .collect()
    }

    fn docker(&mut self, action: Action, names: Vec<String>, cx: &mut Context<Self>) {
        self.stacks.confirm = None;
        if names.is_empty() || self.busy {
            return;
        }
        self.busy = true;
        self.message = None;
        let password = self.elevated.then(|| {
            recall_sudo(&self.host, cx)
                .or_else(|| self.saved_password.clone())
                .unwrap_or_default()
        });
        let source = self.source.clone();
        let windows = self.windows == Some(true);
        cx.spawn(async move |this, cx| {
            let result: Result<(), String> = match source {
                Source::Store(_) => return,
                Source::Local => {
                    cx.background_spawn(async move {
                        let mut command = std::process::Command::new("docker");
                        command.arg(action.verb()).args(&names);
                        #[cfg(windows)]
                        std::os::windows::process::CommandExt::creation_flags(
                            &mut command,
                            0x0800_0000,
                        );
                        let output = command
                            .output()
                            .map_err(|e| format!("No se pudo ejecutar docker: {e}"))?;
                        output.status.success().then_some(()).ok_or_else(|| {
                            String::from_utf8_lossy(&output.stderr).trim().to_string()
                        })
                    })
                    .await
                }
                Source::Remote(remote) => {
                    on_runtime(async move {
                        // Sin stdout, un fallo parcial llega como error y no se pierde.
                        let command = format!("docker {} {}", action.verb(), names.join(" "));
                        let command = if windows {
                            monitor::powershell(&format!(
                                "{command} | Out-Null; exit $LASTEXITCODE"
                            ))
                        } else {
                            format!("{command} >/dev/null")
                        };
                        match password {
                            Some(password) if !windows => {
                                let command = format!("sudo -S -p '' {command}");
                                remote
                                    .exec_input(&command, format!("{password}\n").as_bytes())
                                    .await
                            }
                            _ => remote.exec(&command).await,
                        }
                        .map(drop)
                        .map_err(|e| e.to_string())
                    })
                    .await
                }
            };
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    // La lista se vuelve a pedir para mostrar cómo quedó.
                    Ok(()) => this.table(cx),
                    Err(error) => {
                        if error.contains("incorrect password") {
                            remember_sudo(&this.host, None, cx);
                        }
                        this.message = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{group, safe};

    #[test]
    fn groups_by_compose_project() {
        let row = |cells: &[&str]| cells.iter().map(|c| c.to_string()).collect::<Vec<_>>();
        let stacks = group(&[
            row(&["suelto", "nginx", "Up 2 days", ""]),
            row(&["app-db", "postgres", "Exited (0)", "app"]),
            row(&["app-web", "web", "Up 2 days", "app"]),
        ]);
        let seen: Vec<_> = stacks
            .iter()
            .map(|s| (s.name.as_str(), s.compose, s.containers.len()))
            .collect();
        assert_eq!(seen, [("app", true, 2), ("suelto", false, 1)]);
        assert!(safe("app-web_1.x"));
        for bad in ["", "-f", "a b", "a;rm", "$(x)"] {
            assert!(!safe(bad), "{bad}");
        }
    }
}
