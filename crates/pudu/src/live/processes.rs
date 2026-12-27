//! Procesos en vivo, con su consumo de CPU y memoria y la opción de terminarlos.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pudu_core::monitor::{self, Process};

use super::{Live, Source, bytes, on_runtime, on_session, recall_sudo, remember_sudo};

const EVERY: Duration = Duration::from_secs(3);
const SHOWN: usize = 40;

#[derive(Default)]
pub(super) struct Processes {
    /// Con su porcentaje de un núcleo, como `top`.
    list: Vec<(Process, f32)>,
    by_memory: bool,
    /// Proceso que espera confirmación para terminarse.
    confirm: Option<u32>,
}

fn usage(now: Vec<Process>, before: &HashMap<u32, f64>, seconds: f64) -> Vec<(Process, f32)> {
    now.into_iter()
        .map(|p| {
            // Un PID nuevo (o reutilizado) no tiene con qué compararse.
            let used = before.get(&p.pid).map_or(0., |b| (p.cpu - b).max(0.));
            let percent = (100. * used / seconds.max(0.1)) as f32;
            (p, percent)
        })
        .collect()
}

fn local_processes(system: &mut sysinfo::System) -> Vec<Process> {
    system.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    system
        .processes()
        .iter()
        .filter(|(_, p)| p.thread_kind().is_none())
        .map(|(pid, p)| Process {
            pid: pid.as_u32(),
            name: p.name().to_string_lossy().into_owned(),
            cpu: p.accumulated_cpu_time() as f64 / 1000.,
            memory: p.memory(),
        })
        .collect()
}

impl Live {
    pub(super) fn watch_processes(&mut self, cx: &mut Context<Self>) {
        let source = self.source.clone();
        self._poll = Some(cx.spawn(async move |this, cx| {
            let mut local: Option<sysinfo::System> = None;
            let mut before: Option<(Instant, HashMap<u32, f64>)> = None;
            let mut windows = None;
            loop {
                let result: Result<Vec<Process>, String> = match &source {
                    Source::Store(_) => return,
                    Source::Local => {
                        let taken = local.take();
                        let (system, found) = cx
                            .background_spawn(async move {
                                match taken.map_or_else(
                                    || sysinfo::System::new_all().map_err(|e| e.to_string()),
                                    Ok,
                                ) {
                                    Ok(mut system) => {
                                        let found = local_processes(&mut system);
                                        (Some(system), Ok(found))
                                    }
                                    Err(error) => (None, Err(error)),
                                }
                            })
                            .await;
                        local = system;
                        found
                    }
                    Source::Remote(remote) => {
                        let remote = remote.clone();
                        on_session(move || async move {
                            let windows = match windows {
                                Some(known) => known,
                                None => monitor::is_windows(&remote).await,
                            };
                            let found = monitor::processes(&remote, windows).await?;
                            Ok((windows, found))
                        })
                        .await
                        .map_err(|e| e.to_string())
                        .map(|(found_windows, found)| {
                            windows = Some(found_windows);
                            found
                        })
                    }
                };
                let alive = this.update(cx, |this, cx| {
                    this.windows = windows;
                    match result {
                        Ok(found) => {
                            let now = Instant::now();
                            let totals = found.iter().map(|p| (p.pid, p.cpu)).collect();
                            let (at, seen) = before.take().unwrap_or((now, HashMap::new()));
                            this.processes.list =
                                usage(found, &seen, now.duration_since(at).as_secs_f64());
                            before = Some((now, totals));
                        }
                        Err(error) => this.message = Some(error),
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
                cx.background_executor().timer(EVERY).await;
            }
        }));
    }

    pub(super) fn process_rows(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let muted = cx.theme().muted_foreground;
        let by_memory = self.processes.by_memory;
        let mut list: Vec<&(Process, f32)> = self.processes.list.iter().collect();
        list.sort_by(|a, b| {
            let memory = b.0.memory.cmp(&a.0.memory);
            if by_memory {
                memory
            } else {
                b.1.total_cmp(&a.1).then(memory)
            }
        });
        let order = |id: &'static str, label: &'static str, memory: bool| {
            Button::new(id)
                .xsmall()
                .label(label)
                .map(|b| {
                    if by_memory == memory {
                        b.primary()
                    } else {
                        b.outline()
                    }
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.processes.by_memory = memory;
                    cx.notify();
                }))
        };
        let header = div()
            .flex()
            .gap_2()
            .px_3()
            .py_2()
            .items_center()
            .child(div().text_xs().text_color(muted).child("Ordenar por"))
            .child(order("by-cpu", "CPU", false))
            .child(order("by-memory", "Memoria", true));
        let rows = list.into_iter().take(SHOWN).map(|(process, cpu)| {
            let pid = process.pid;
            let asking = self.processes.confirm == Some(pid);
            let end = |id: &'static str, label: &'static str, force: bool| {
                Button::new((id, pid as usize))
                    .xsmall()
                    .label(label)
                    .on_click(cx.listener(move |this, _, _, cx| this.kill(pid, force, cx)))
            };
            div()
                .flex()
                .flex_col()
                .px_3()
                .py_1()
                .text_xs()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().truncate().child(process.name.clone()))
                        .child(
                            div()
                                .w(px(46.))
                                .when(*cpu >= 50., |d| d.text_color(cx.theme().warning))
                                .child(format!("{cpu:.0} %")),
                        )
                        .child(div().w(px(60.)).child(bytes(process.memory)))
                        .child(
                            Button::new(("ask-kill", pid as usize))
                                .xsmall()
                                .ghost()
                                .icon(IconName::X)
                                .tooltip(format!("Terminar proceso {pid}"))
                                .accessibility_label("Terminar proceso")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.processes.confirm = (!asking).then_some(pid);
                                    cx.notify();
                                })),
                        ),
                )
                .when(asking, |d| {
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .py_1()
                            .child(div().flex_1().text_color(muted).child(format!("PID {pid}")))
                            .child(end("kill", "Terminar", false).primary())
                            .when(self.windows != Some(true), |d| {
                                d.child(end("force", "Forzar", true).outline())
                            }),
                    )
                })
        });
        std::iter::once(header).chain(rows).collect()
    }

    fn kill(&mut self, pid: u32, force: bool, cx: &mut Context<Self>) {
        self.processes.confirm = None;
        self.message = None;
        let windows = self.windows == Some(true);
        let password = self.elevated.then(|| {
            recall_sudo(&self.host, cx)
                .or_else(|| self.saved_password.clone())
                .unwrap_or_default()
        });
        let source = self.source.clone();
        cx.spawn(async move |this, cx| {
            let result: Result<(), String> = match source {
                Source::Store(_) => return,
                Source::Local => {
                    cx.background_spawn(async move { kill_local(pid, force) })
                        .await
                }
                Source::Remote(remote) => {
                    on_runtime(async move {
                        let command = monitor::kill_command(pid, force, windows);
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
                if let Err(error) = result {
                    if error.contains("incorrect password") {
                        remember_sudo(&this.host, None, cx);
                    }
                    this.message = Some(error);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

fn kill_local(pid: u32, force: bool) -> Result<(), String> {
    let mut system = sysinfo::System::new_all().map_err(|e| e.to_string())?;
    system.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    let process = system
        .process(sysinfo::Pid::from_u32(pid))
        .ok_or("El proceso ya no existe")?;
    // Windows no tiene SIGTERM: ahí `kill_with` devuelve `None`.
    let done = match (force, process.kill_with(sysinfo::Signal::Term)) {
        (false, Some(sent)) => sent,
        _ => process.kill(),
    };
    done.then_some(())
        .ok_or_else(|| "No se pudo terminar: operation not permitted".into())
}

#[cfg(test)]
mod tests {
    use super::{HashMap, Process, usage};

    #[test]
    fn cpu_percent_from_two_reads() {
        let process = |pid, cpu| Process {
            pid,
            cpu,
            name: String::new(),
            memory: 1,
        };
        let before = HashMap::from([(1, 10.0)]);
        let found = usage(vec![process(1, 11.5), process(2, 50.0)], &before, 3.0);
        assert_eq!((found[0].1, found[1].1), (50.0, 0.0));
    }
}
