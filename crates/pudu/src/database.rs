//! Pestaña de base de datos: tablas a la izquierda, consulta y resultado a la derecha.

use std::collections::BTreeMap;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::{ActiveTheme, Disableable, Sizable};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pudu_core::db::{self, Grid};
use pudu_core::model::Target;

use crate::live::on_session;
use crate::terminal::{Connected, TrustHost, Unknown, trust_notice, unknown_of};

pub struct DatabaseView {
    focus: FocusHandle,
    db: Option<db::Shared>,
    tables: Vec<String>,
    sql: Entity<TextareaState>,
    write: bool,
    grid: Grid,
    busy: bool,
    message: Option<String>,
    unknown: Option<Unknown>,
}

impl EventEmitter<TrustHost> for DatabaseView {}
impl EventEmitter<Connected> for DatabaseView {}

impl DatabaseView {
    pub fn new(
        address: String,
        route: Vec<Target>,
        password: String,
        known: BTreeMap<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sql = cx.new(|cx| TextareaState::new(window, cx).rows(5));
        cx.spawn(async move |this, cx| {
            let opened = on_session(move || async move {
                let mut db = db::connect(&address, route, password, &known).await?;
                let tables = db.tables().await?;
                Ok((db, tables))
            })
            .await;
            // Falla solo si la pestaña ya se cerró.
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match opened {
                    Ok((db, tables)) => {
                        this.db = Some(Arc::new(db.into()));
                        this.tables = tables;
                        cx.emit(Connected);
                    }
                    Err(error) => match unknown_of(&error) {
                        Some(unknown) => this.unknown = Some(unknown),
                        None => this.message = Some(error.to_string()),
                    },
                }
                cx.notify();
            });
        })
        .detach();
        DatabaseView {
            focus: cx.focus_handle(),
            db: None,
            tables: Vec::new(),
            sql,
            write: false,
            grid: Grid::default(),
            busy: true,
            message: None,
            unknown: None,
        }
    }

    fn run(&mut self, cx: &mut Context<Self>) {
        let sql = self.sql.read(cx).value().trim().to_string();
        let Some(db) = self.db.clone() else { return };
        if self.busy || sql.is_empty() {
            return;
        }
        self.busy = true;
        self.message = None;
        let write = self.write;
        cx.spawn(async move |this, cx| {
            let result =
                on_session(move || async move { db.lock().await.query(&sql, write).await }).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(grid) => this.grid = grid,
                    Err(error) => this.message = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn open_table(&mut self, table: String, window: &mut Window, cx: &mut Context<Self>) {
        // Ocupada la conexión, no se cambia la consulta que se está viendo.
        let Some(sql) = self
            .db
            .as_ref()
            .and_then(|db| db.try_lock().ok().map(|db| db.preview(&table)))
        else {
            return;
        };
        self.sql
            .update(cx, |input, cx| input.set_value(sql, window, cx));
        self.run(cx);
    }
}

const CELL_WIDTH: f32 = 180.;

fn row_of(cells: &[String]) -> Div {
    div().flex().children(cells.iter().map(|cell| {
        div()
            .w(px(CELL_WIDTH))
            .flex_none()
            .px_2()
            .py_1()
            .truncate()
            .child(cell.replace(['\n', '\r'], " "))
    }))
}

impl Focusable for DatabaseView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DatabaseView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        if let Some(unknown) = &self.unknown {
            return div().size_full().child(trust_notice(unknown, cx));
        }
        let tables = self.tables.iter().enumerate().map(|(index, name)| {
            let table = name.clone();
            div()
                .id(("table", index))
                .px_3()
                .py_1()
                .text_sm()
                .truncate()
                .cursor_pointer()
                .hover(|d| d.bg(cx.theme().secondary))
                .child(name.clone())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_table(table.clone(), window, cx)
                }))
        });
        let count = self.grid.rows.len();
        let width = px(CELL_WIDTH * self.grid.columns.len().max(1) as f32);
        let rows = uniform_list(
            "rows",
            count,
            cx.processor(
                move |this: &mut Self, range: std::ops::Range<usize>, _, cx| {
                    let border = cx.theme().border;
                    range
                        .filter_map(|i| this.grid.rows.get(i))
                        .map(|cells| row_of(cells).border_b_1().border_color(border))
                        .collect::<Vec<_>>()
                },
            ),
        )
        .flex_1()
        .w(width);
        let status = self.message.clone().map_or_else(
            || {
                let note = if self.busy {
                    "Trabajando…".to_string()
                } else if self.grid.note.is_empty() {
                    format!("{count} filas")
                } else {
                    self.grid.note.clone()
                };
                div().text_color(muted).child(note)
            },
            |error| div().text_color(cx.theme().danger).child(error),
        );
        let write = self.write;
        div()
            .flex()
            .size_full()
            .child(
                div()
                    .id("tables")
                    .w(px(220.))
                    .flex_none()
                    .h_full()
                    .overflow_y_scroll()
                    .border_r_1()
                    .border_color(border)
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .text_xs()
                            .text_color(muted)
                            .child("TABLAS"),
                    )
                    .children(tables),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .h_full()
                    .overflow_hidden()
                    .p_3()
                    .gap_2()
                    .child(Textarea::new(&self.sql))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("run")
                                    .primary()
                                    .small()
                                    .label("Ejecutar")
                                    .disabled(self.busy || self.db.is_none())
                                    .on_click(cx.listener(|this, _, _, cx| this.run(cx))),
                            )
                            .child(
                                Button::new("write")
                                    .small()
                                    .outline()
                                    .when(write, |b| b.text_color(cx.theme().danger))
                                    .label(if write {
                                        "Escritura permitida"
                                    } else {
                                        "Solo lectura"
                                    })
                                    .tooltip("Cambiar entre solo lectura y escritura")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.write = !this.write;
                                        cx.notify();
                                    })),
                            )
                            .child(status.flex_1().text_sm()),
                    )
                    .child(
                        div()
                            .id("grid")
                            .flex_1()
                            .overflow_x_scroll()
                            .text_xs()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .h_full()
                                    .w(width)
                                    .child(
                                        row_of(&self.grid.columns)
                                            .font_weight(FontWeight::BOLD)
                                            .border_b_1()
                                            .border_color(border),
                                    )
                                    .child(rows),
                            ),
                    ),
            )
    }
}
