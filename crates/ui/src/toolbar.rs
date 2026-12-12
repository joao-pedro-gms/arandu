//! Cromo da janela: barra de ferramentas, barra de operações, barra de
//! status (com hints dinâmicos do keymap) e overlay de atalhos (F1).
//!
//! Extraído de `lib.rs` (#40) — métodos de desenho de `AranduApp` num
//! `impl` próprio do módulo.

use arandu_config::Action;
use arandu_core::ops::{OpKind, Progress};
use egui::{Align, Label, Layout, Rect, RichText, Ui, UiBuilder, vec2};

use super::git_panel::GitTab;
use super::util::action_description;
use super::{APP_NAME, AranduApp, STATUS_HINTS};

impl AranduApp {
    pub(super) fn draw_toolbar(&mut self, ui: &mut Ui, rect: Rect) {
        let faint = ui.visuals().faint_bg_color;
        let separator = ui.visuals().widgets.noninteractive.bg_stroke;
        ui.painter().rect_filled(rect, 0.0, faint);
        ui.painter().hline(rect.x_range(), rect.bottom(), separator);

        ui.scope_builder(
            UiBuilder::new().max_rect(rect.shrink2(vec2(10.0, 0.0))),
            |ui| {
                // Alvo vertical uniforme e ritmo horizontal: 4pt dentro de um
                // grupo, 8pt entre grupos.
                ui.spacing_mut().item_spacing.x = 4.0;
                const CONTROL_H: f32 = 28.0;
                ui.horizontal_centered(|ui| {
                    let menu = ui
                        .add(
                            egui::Button::new(RichText::new(rust_i18n::t!("menu")).size(14.0))
                                .frame(false)
                                .min_size(vec2(0.0, CONTROL_H)),
                        )
                        .on_hover_text(rust_i18n::t!("menu"));
                    egui::Popup::menu(&menu).show(|ui| {
                        ui.label(format!("{APP_NAME} v{}", env!("CARGO_PKG_VERSION")));
                    });

                    ui.separator();
                    ui.label(RichText::new(APP_NAME).strong());

                    ui.add_space(4.0);
                    let git_hint = self
                        .keymap
                        .effective(Action::ToggleGitPanel)
                        .into_iter()
                        .next()
                        .map(|binding| {
                            format!("{binding} {}", action_description(Action::ToggleGitPanel))
                        })
                        .unwrap_or_default();
                    let git_button = ui
                        .add(
                            egui::Button::new(RichText::new(rust_i18n::t!("git_title")).size(14.0))
                                .frame(false)
                                .min_size(vec2(0.0, CONTROL_H)),
                        )
                        .on_hover_text(git_hint);
                    if git_button.clicked() {
                        self.toggle_git_panel();
                    }

                    let plugins_button = ui
                        .add(
                            egui::Button::new(RichText::new(rust_i18n::t!("plugins")).size(14.0))
                                .frame(false)
                                .min_size(vec2(0.0, CONTROL_H)),
                        )
                        .on_hover_text(rust_i18n::t!("plugins_hint"));
                    if plugins_button.clicked() {
                        self.ensure_plugins();
                    }
                    self.draw_plugins_menu(&plugins_button);

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let theme_button = ui
                            .add(
                                egui::Button::new(
                                    RichText::new(self.config.theme.name.clone())
                                        .size(12.5)
                                        .color(ui.visuals().weak_text_color()),
                                )
                                .frame(false)
                                .min_size(vec2(0.0, CONTROL_H)),
                            )
                            .on_hover_text(rust_i18n::t!("toggle_theme"));
                        if theme_button.clicked() {
                            self.cycle_theme(ui.ctx());
                        }

                        let view_mode = self.active_panel().view_mode;
                        let view_hint = self
                            .keymap
                            .effective(Action::ToggleViewMode)
                            .into_iter()
                            .next()
                            .map(|binding| {
                                format!("{binding} {}", action_description(Action::ToggleViewMode))
                            })
                            .unwrap_or_else(|| action_description(Action::ToggleViewMode));
                        let view_button = ui
                            .add(
                                egui::Button::new(
                                    RichText::new(view_mode.label())
                                        .size(12.5)
                                        .color(ui.visuals().weak_text_color()),
                                )
                                .frame(false)
                                .min_size(vec2(0.0, CONTROL_H)),
                            )
                            .on_hover_text(view_hint);
                        if view_button.clicked() {
                            self.active_panel_mut().toggle_view_mode();
                        }

                        // Busca: mesma ação do quick-open (Ctrl+P).
                        ui.add_space(4.0);
                        let search_hint = self
                            .keymap
                            .effective(Action::ToggleQuickOpen)
                            .into_iter()
                            .next()
                            .map(|binding| {
                                format!("{binding} {}", action_description(Action::ToggleQuickOpen))
                            })
                            .unwrap_or_else(|| {
                                action_description(Action::ToggleQuickOpen).to_owned()
                            });
                        let search = ui
                            .add(
                                egui::Button::new(rust_i18n::t!("search"))
                                    .frame(false)
                                    .min_size(vec2(0.0, CONTROL_H)),
                            )
                            .on_hover_text(search_hint);
                        if search.clicked() {
                            self.open_quick_open();
                        }
                    });
                });
            },
        );
    }

    pub(super) fn draw_ops_bar(&mut self, ui: &mut Ui, rect: Rect) {
        let faint = ui.visuals().faint_bg_color;
        let separator = ui.visuals().widgets.noninteractive.bg_stroke;
        ui.painter().rect_filled(rect, 0.0, faint);
        ui.painter().hline(rect.x_range(), rect.top(), separator);

        let Some(current) = &self.ops.current else {
            return;
        };
        let kind = current.kind;
        let name = current.name.clone();
        let progress = current.progress.clone();
        let percent = progress
            .as_ref()
            .map(|progress| (progress.fraction() * 100.0).round() as u32)
            .unwrap_or(0);
        let fraction = progress
            .as_ref()
            .map(Progress::fraction)
            .unwrap_or_default();
        let verb = match kind {
            OpKind::Copy => rust_i18n::t!("copying"),
            OpKind::Move => rust_i18n::t!("moving"),
            OpKind::Delete => rust_i18n::t!("deleting"),
            OpKind::Rename => rust_i18n::t!("renaming"),
        };
        let label = format!("{verb} {name} — {percent}%");
        let mut cancel = false;

        ui.scope_builder(
            UiBuilder::new().max_rect(rect.shrink2(vec2(10.0, 0.0))),
            |ui| {
                ui.horizontal_centered(|ui| {
                    ui.add(Label::new(RichText::new(label).size(13.0)).truncate());
                    ui.add_space(8.0);
                    ui.add(
                        egui::ProgressBar::new(fraction)
                            .desired_width(200.0)
                            .text(format!("{percent}%")),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .button(rust_i18n::t!("cancel_operation"))
                            .on_hover_text(rust_i18n::t!("cancel_operation"))
                            .clicked()
                        {
                            cancel = true;
                        }
                    });
                });
            },
        );

        if cancel {
            self.queue.cancel();
        }
    }

    pub(super) fn draw_status_bar(&mut self, ui: &mut Ui, rect: Rect) {
        // Cores copiadas (todas `Copy`) para não manter `ui` emprestado
        // imutavelmente enquanto o corpo chama métodos que pedem `&mut Ui`.
        let faint = ui.visuals().faint_bg_color;
        let separator = ui.visuals().widgets.noninteractive.bg_stroke;
        let error_color = ui.visuals().error_fg_color;
        let text_color = ui.visuals().text_color();
        let weak = ui.visuals().weak_text_color();
        ui.painter().rect_filled(rect, 0.0, faint);
        ui.painter().hline(rect.x_range(), rect.top(), separator);

        let panel = self.active_panel();
        let items = rust_i18n::t!("items_count", count = panel.item_count());
        let selected = rust_i18n::t!("selected_count", count = panel.selected_count());
        let path = panel.cwd.display().to_string();
        let notice = self
            .ops
            .notice
            .as_ref()
            .filter(|n| !n.expired())
            .map(|notice| {
                let color = if notice.error {
                    error_color
                } else {
                    text_color
                };
                (notice.text.clone(), color)
            });
        let hints = self.status_hints();

        ui.scope_builder(
            UiBuilder::new().max_rect(rect.shrink2(vec2(10.0, 0.0))),
            |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(RichText::new(format!("{items} · {selected}")).color(weak));
                    ui.add_space(12.0);
                    ui.add(Label::new(RichText::new(path).color(weak)).truncate());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if !hints.is_empty() {
                            ui.add(
                                Label::new(RichText::new(&hints).size(12.5).color(weak)).truncate(),
                            );
                        }
                        if let Some((text, color)) = notice {
                            ui.add_space(12.0);
                            ui.add(Label::new(RichText::new(text).color(color)).truncate());
                        }
                    });
                });
            },
        );
    }

    /// Hints compactos da status bar, decididos pelo estado atual:
    /// painel Git focado (ações da aba), modal aberto (hints padrão) ou as
    /// ações principais do painel de arquivos.
    pub(super) fn status_hints(&self) -> String {
        let git_branch = !self.modal_open() && self.git.visible && self.git.focused;
        let tab = if git_branch {
            self.git.tab
        } else {
            GitTab::Status
        };
        if let Some((cached_branch, cached_tab, cached)) = self.status_hints_cache.borrow().as_ref()
            && *cached_branch == git_branch
            && *cached_tab == tab
        {
            return cached.clone();
        }
        let text = if git_branch {
            match self.git.tab {
                GitTab::Branches => rust_i18n::t!("git_branches_hint").to_string(),
                GitTab::Stashes => rust_i18n::t!("git_stashes_hint").to_string(),
                _ => self
                    .keymap
                    .effective(Action::ToggleGitPanel)
                    .into_iter()
                    .next()
                    .map(|binding| {
                        format!("{binding} {}", action_description(Action::ToggleGitPanel))
                    })
                    .unwrap_or_else(|| action_description(Action::ToggleGitPanel).to_owned()),
            }
        } else {
            self.default_status_hints()
        };
        *self.status_hints_cache.borrow_mut() = Some((git_branch, tab, text.clone()));
        text
    }

    /// Hints das ações principais, gerados do keymap efetivo:
    /// `F3 Preview · F5 Copy · ...`. Ações sem binding (ex.: `move` no preset
    /// vim) são omitidas.
    pub(super) fn default_status_hints(&self) -> String {
        // O keymap não muda após o load: monta uma vez e clona o cache.
        self.default_hints_cache
            .get_or_init(|| {
                STATUS_HINTS
                    .iter()
                    .filter_map(|action| {
                        let binding = self.keymap.effective(*action).into_iter().next()?;
                        Some(format!("{binding} {}", action_description(*action)))
                    })
                    .collect::<Vec<_>>()
                    .join(" · ")
            })
            .clone()
    }

    /// Cheatsheet de atalhos sobre o conteúdo (F1).
    ///
    /// Segue o padrão de `draw_dialogs` (um `egui::Modal`), que também escurece
    /// o fundo e bloqueia a interação por trás. Fecha com F1, Escape (tratado
    /// em `handle_keyboard`) ou clique fora do painel.
    pub(super) fn draw_hints_overlay(&mut self, ctx: &egui::Context) {
        if !self.show_hints {
            return;
        }

        let entries: Vec<(String, String)> = Action::ALL
            .iter()
            .map(|action| {
                let binding = self
                    .keymap
                    .effective(*action)
                    .into_iter()
                    .next()
                    .map_or_else(|| "—".to_owned(), |binding| binding.to_string());
                (binding, action_description(*action))
            })
            .collect();
        let rows = entries.len().div_ceil(2);

        let modal = egui::Modal::new(egui::Id::unique("hints-cheatsheet")).show(ctx, |ui| {
            ui.set_min_width(560.0);
            ui.heading(rust_i18n::t!("hints_title"));
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(6.0);
            let accent = ui.visuals().selection.stroke.color;
            // Duas colunas de largura igual; cada uma com o par
            // atalho/descrição alinhado em grid próprio.
            ui.columns(2, |columns| {
                for (column_index, column_ui) in columns.iter_mut().enumerate() {
                    egui::Grid::new(("hints-grid", column_index))
                        .num_columns(2)
                        .spacing([16.0, 6.0])
                        .min_col_width(80.0)
                        .show(column_ui, |ui| {
                            for row in 0..rows {
                                let Some((binding, description)) =
                                    entries.get(column_index * rows + row)
                                else {
                                    continue;
                                };
                                ui.label(RichText::new(binding).strong().color(accent));
                                ui.label(description);
                                ui.end_row();
                            }
                        });
                }
            });
        });

        if modal.should_close() {
            self.show_hints = false;
        }
    }
}
