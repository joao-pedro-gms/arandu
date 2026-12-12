//! Entrada por teclado: bindings pressionados, despacho de ações e o
//! manipulador principal de atalhos.
//!
//! Extraído de `lib.rs` (#40). O despacho continua não-exclusivo como antes
//! (flags independentes por ação, gates de modal/foco em ordem) — tornar a
//! cadeia exclusiva é mudança de comportamento para fatia própria.

use arandu_config::{Action, KeyBinding, Modifiers as KeyModifiers};
use arandu_core::ops::OpKind;
use egui::{Key, Modifiers};

use super::git_panel::{BranchDialog, GitConfirm, GitTab, StashDialog};
use super::panel::ViewMode;
use super::util::key_name;
use super::{AranduApp, Dialog, Notice};

impl AranduApp {
    /// Alguma tecla pressionada no frame casa com os bindings da ação?
    pub(super) fn action_pressed(&self, action: Action, pressed: &[KeyBinding]) -> bool {
        self.keymap
            .effective(action)
            .iter()
            .any(|binding| pressed.iter().any(|key| binding.matches(key)))
    }

    /// Trata atalhos globais antes de desenhar os widgets, casando as teclas
    /// pressionadas no frame contra o `Keymap` efetivo.
    ///
    /// Com um diálogo de confirmação aberto, Enter/Escape continuam fixos.
    /// Com a renomeação aberta, a digitação vai para o `TextEdit`. Com o
    /// cheatsheet aberto (F1), os demais atalhos ficam suspensos; fechá-lo com
    /// F1/Escape é tratado aqui e o clique fora no próprio overlay. O diálogo
    /// de confirmação tem prioridade: o cheatsheet não abre enquanto ele
    /// estiver ativo (e os dois nunca ficam abertos ao mesmo tempo).
    pub(super) fn handle_keyboard(&mut self, ctx: &egui::Context) {
        if matches!(self.dialog, Some(Dialog::DeleteConfirm(_))) {
            let (enter, escape) = ctx.input_mut(|i| {
                (
                    i.consume_key(Modifiers::NONE, Key::Enter),
                    i.consume_key(Modifiers::NONE, Key::Escape),
                )
            });
            if enter {
                self.confirm_delete();
            } else if escape {
                self.dialog = None;
            }
            return;
        }

        // O `TextEdit` dos diálogos de renomeação/edição de tags/"Abrir com"
        // recebe a digitação; os atalhos globais ficam suspensos.
        if matches!(
            self.dialog,
            Some(Dialog::Rename(_) | Dialog::TagEditor(_) | Dialog::OpenWith(_))
        ) {
            return;
        }

        // Quick-open: o campo de busca captura a digitação. Setas percorrem a
        // lista, Enter ativa o item focado e Esc/Ctrl+P fecham o overlay.
        if self.quick_open.open {
            let pressed = pressed_keys(ctx);
            let toggle = self.action_pressed(Action::ToggleQuickOpen, &pressed);
            let (escape, up, down, enter) = ctx.input_mut(|input| {
                (
                    input.consume_key(Modifiers::NONE, Key::Escape),
                    input.consume_key(Modifiers::NONE, Key::ArrowUp),
                    input.consume_key(Modifiers::NONE, Key::ArrowDown),
                    input.consume_key(Modifiers::NONE, Key::Enter),
                )
            });

            if toggle || escape {
                self.quick_open.open = false;
                return;
            }
            if !self.quick_open.results.is_empty() {
                let last = self.quick_open.results.len() - 1;
                if up {
                    self.quick_open.focus = self.quick_open.focus.saturating_sub(1);
                }
                if down {
                    self.quick_open.focus = (self.quick_open.focus + 1).min(last);
                }
            }
            if enter {
                self.activate_quick_open();
            }
            return;
        }

        // Diálogos das ferramentas: Esc (e, no caso dos checksums, a própria
        // ação) fecham; o restante da digitação/atalhos fica suspenso. O
        // cálculo em background pode terminar sozinho e o resultado é
        // descartado ao fechar.
        if matches!(self.dialog, Some(Dialog::Checksums(_))) {
            let pressed = pressed_keys(ctx);
            let escape = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
            if escape || self.action_pressed(Action::Checksums, &pressed) {
                self.dialog = None;
            }
            return;
        }
        if matches!(self.dialog, Some(Dialog::BatchRename(_))) {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                self.dialog = None;
            }
            return;
        }
        if matches!(self.dialog, Some(Dialog::Compress(_))) {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                self.dialog = None;
            }
            return;
        }

        // A digitação da mensagem de commit tem prioridade sobre os atalhos.
        if self.git.visible && self.git.commit_focused {
            return;
        }
        // Diálogos do painel Git tratam Esc/Enter por conta própria.
        if self.git.visible
            && (self.git.branch_dialog.is_some()
                || self.git.stash_dialog.is_some()
                || self.git.confirm.is_some()
                || self.git.notice.is_some())
        {
            return;
        }

        // Splitter por teclado: Ctrl+←/→ redimensiona os painéis (o desenho
        // continua impondo a largura mínima de cada lado).
        let (split_left, split_right) = ctx.input_mut(|input| {
            (
                input.consume_key(Modifiers::CTRL, Key::ArrowLeft),
                input.consume_key(Modifiers::CTRL, Key::ArrowRight),
            )
        });
        if split_left {
            self.split = (self.split - 0.02).clamp(0.05, 0.95);
            return;
        }
        if split_right {
            self.split = (self.split + 0.02).clamp(0.05, 0.95);
            return;
        }

        let pressed = pressed_keys(ctx);

        let toggle_hints = self.action_pressed(Action::ShowHints, &pressed);
        if self.show_hints {
            let escape = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
            if toggle_hints || escape {
                self.show_hints = false;
            }
            return;
        }
        if toggle_hints {
            self.show_hints = true;
            return;
        }

        if self.action_pressed(Action::ToggleQuickOpen, &pressed) {
            self.open_quick_open();
            return;
        }

        let toggle_preview = self.action_pressed(Action::TogglePreview, &pressed);
        // Ctrl+Shift+G também satisfaz o binding de Ctrl+G (o matching ignora
        // Shift em letras), então o log tem precedência quando Shift está ativo.
        let toggle_git_log = pressed.iter().any(|key| {
            key.mods.shift
                && self
                    .keymap
                    .effective(Action::ToggleGitLog)
                    .iter()
                    .any(|binding| binding.matches(key))
        });
        let toggle_git = !toggle_git_log && self.action_pressed(Action::ToggleGitPanel, &pressed);
        let toggle_view_mode = self.action_pressed(Action::ToggleViewMode, &pressed);
        let toggle_panel = self.action_pressed(Action::TogglePanel, &pressed);
        let up = self.action_pressed(Action::NavigateUp, &pressed);
        let down = self.action_pressed(Action::NavigateDown, &pressed);
        let enter = self.action_pressed(Action::Enter, &pressed);
        let back = self.action_pressed(Action::GoBack, &pressed);
        let copy = self.action_pressed(Action::Copy, &pressed);
        let moving = self.action_pressed(Action::Move, &pressed);
        let rename = self.action_pressed(Action::Rename, &pressed);
        let delete = self.action_pressed(Action::Delete, &pressed);
        let undo = self.action_pressed(Action::Undo, &pressed);
        let cycle_theme = self.action_pressed(Action::CycleTheme, &pressed);
        let quit = self.action_pressed(Action::Quit, &pressed);
        let tag_files = self.action_pressed(Action::TagFiles, &pressed);
        let checksums = self.action_pressed(Action::Checksums, &pressed);
        let batch_rename = self.action_pressed(Action::BatchRename, &pressed);
        let compress = self.action_pressed(Action::Compress, &pressed);
        let extract = self.action_pressed(Action::Extract, &pressed);
        let open_with_default = self.action_pressed(Action::OpenWithDefault, &pressed);
        let open_with = self.action_pressed(Action::OpenWith, &pressed);

        // Dispatch exclusivo: no máximo um toggle por frame (ordem de
        // prioridade como antes). A navegação abaixo segue composável —
        // setas/Enter são teclas distintas que se combinam de propósito.
        if toggle_preview {
            self.preview.visible = !self.preview.visible;
        } else if toggle_git {
            self.toggle_git_panel();
        } else if toggle_git_log {
            self.open_git_log();
        } else if toggle_view_mode {
            self.active_panel_mut().toggle_view_mode();
        } else if toggle_panel {
            self.active = self.active.other();
        }

        let mut git_consumed_delete = false;
        {
            let view_mode = self.active_panel().view_mode;
            // No modo ícones, as setas horizontais percorrem a grade. Como não
            // há ações dedicadas para elas (o keymap permanece enxuto), são
            // consumidas diretamente do input neste frame.
            let (grid_left, grid_right) = if view_mode == ViewMode::Icons {
                ctx.input_mut(|input| {
                    (
                        input.consume_key(Modifiers::NONE, Key::ArrowLeft),
                        input.consume_key(Modifiers::NONE, Key::ArrowRight),
                    )
                })
            } else {
                (false, false)
            };

            let mut git_navigated = false;
            if self.git.visible && self.git.focused {
                if ctx.input_mut(|input| input.consume_key(Modifiers::SHIFT, Key::Tab)) {
                    self.git.tab = self.git.tab.next();
                    self.git.focus = 0;
                    git_navigated = true;
                }
                // Delete pertence ao painel Git: nas abas sem ação de exclusão
                // ele é consumido e avisa o usuário em vez de excluir arquivos.
                if delete && !matches!(self.git.tab, GitTab::Branches | GitTab::Stashes) {
                    git_consumed_delete = true;
                    self.ops.notice = Some(Notice::info(
                        rust_i18n::t!("git_delete_unavailable").to_string(),
                    ));
                }
                match self.git.tab {
                    GitTab::Status => {
                        let row_count = self.git_rows().len();
                        if row_count > 0 {
                            if up {
                                self.git.focus = self.git.focus.saturating_sub(1);
                            }
                            if down {
                                self.git.focus = (self.git.focus + 1).min(row_count - 1);
                            }
                            if enter {
                                let focus = self.git.focus.min(row_count - 1);
                                let (staged, path) = self.git_rows()[focus].clone();
                                self.git_toggle(path, !staged);
                            }
                            git_navigated = up || down || enter;
                        }
                    }
                    GitTab::Log => {
                        if !self.git.log.is_empty() {
                            if up {
                                self.git.focus = self.git.focus.saturating_sub(1);
                            }
                            if down {
                                self.git.focus = (self.git.focus + 1).min(self.git.log.len() - 1);
                            }
                            // Enter é reservado para ações futuras sobre commits.
                            git_navigated = up || down || enter;
                        }
                    }
                    GitTab::Blame => {}
                    GitTab::Branches => {
                        // Delete é do painel Git nesta aba, nunca dos arquivos.
                        git_consumed_delete |= delete;
                        if !self.git.branches.is_empty() {
                            if up {
                                self.git.focus = self.git.focus.saturating_sub(1);
                            }
                            if down {
                                self.git.focus =
                                    (self.git.focus + 1).min(self.git.branches.len() - 1);
                            }
                            let selected = self
                                .git
                                .branches
                                .get(self.git.focus.min(self.git.branches.len() - 1))
                                .cloned();
                            if enter
                                && let Some(branch) = &selected
                                && !branch.current
                            {
                                self.git.confirm =
                                    Some(GitConfirm::CheckoutBranch(branch.name.clone()));
                            }
                            if let Some(branch) = &selected {
                                if delete && !branch.current {
                                    self.git.confirm =
                                        Some(GitConfirm::DeleteBranch(branch.name.clone()));
                                    git_consumed_delete = true;
                                }
                                let new_branch = ctx
                                    .input_mut(|input| input.consume_key(Modifiers::NONE, Key::N));
                                if new_branch {
                                    self.git.branch_dialog = Some(BranchDialog {
                                        needs_focus: true,
                                        name: String::new(),
                                        error: None,
                                    });
                                }
                                git_navigated = up || down || enter || delete || new_branch;
                            }
                        }
                    }
                    GitTab::Stashes => {
                        // Delete não exclui arquivos quando a aba Stashes está ativa.
                        git_consumed_delete = delete;
                        git_navigated = delete;
                        if !self.git.stashes.is_empty() {
                            if up {
                                self.git.focus = self.git.focus.saturating_sub(1);
                            }
                            if down {
                                self.git.focus =
                                    (self.git.focus + 1).min(self.git.stashes.len() - 1);
                            }
                            let selected = self
                                .git
                                .stashes
                                .get(self.git.focus.min(self.git.stashes.len() - 1))
                                .cloned();
                            if enter && let Some(stash) = &selected {
                                self.git.confirm = Some(GitConfirm::PopStash(stash.id.clone()));
                            }
                            let stash_push =
                                ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::S));
                            if stash_push {
                                self.git.stash_dialog = Some(StashDialog {
                                    needs_focus: true,
                                    message: String::new(),
                                    error: None,
                                });
                            }
                            git_navigated = up || down || enter || stash_push || delete;
                        }
                    }
                }
            }

            if !git_navigated {
                let panel = self.active_panel_mut();
                if up {
                    if view_mode == ViewMode::Icons {
                        panel.move_focus_row(-1);
                    } else {
                        panel.move_focus(-1);
                    }
                }
                if down {
                    if view_mode == ViewMode::Icons {
                        panel.move_focus_row(1);
                    } else {
                        panel.move_focus(1);
                    }
                }
                if grid_left {
                    panel.move_focus_column(-1);
                }
                if grid_right {
                    panel.move_focus_column(1);
                }
                if enter {
                    panel.open_focused();
                }
                if back {
                    panel.go_up();
                }
            }
        }
        // Ações-ferramenta exclusivas: uma por frame, na ordem acima.
        // Antes, Copy+Delete (ou Move+Undo) no mesmo frame disparavam
        // juntos — combinação destrutiva acidental via key-repeat/paste.
        if copy {
            self.start_transfer(OpKind::Copy);
        } else if moving {
            self.start_transfer(OpKind::Move);
        } else if rename {
            self.start_rename();
        } else if tag_files {
            self.start_tag_editor();
        } else if checksums {
            self.start_checksums();
        } else if batch_rename {
            self.start_batch_rename();
        } else if compress {
            self.start_compress();
        } else if extract {
            self.start_extract();
        } else if open_with_default {
            self.open_with_default();
        } else if open_with {
            self.start_open_with();
        } else if delete && !git_consumed_delete {
            self.request_delete();
        } else if undo {
            self.undo_last();
        } else if cycle_theme {
            self.cycle_theme(ctx);
        } else if quit {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

/// Teclas pressionadas neste frame, no vocabulário do [`Keymap`].
pub(super) fn pressed_keys(ctx: &egui::Context) -> Vec<KeyBinding> {
    ctx.input(|input| {
        input
            .events
            .iter()
            .filter_map(|event| {
                if let egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = event
                {
                    Some(KeyBinding {
                        mods: KeyModifiers {
                            ctrl: modifiers.ctrl,
                            alt: modifiers.alt,
                            shift: modifiers.shift,
                            logo: modifiers.mac_cmd,
                        },
                        key: key_name(*key),
                    })
                } else {
                    None
                }
            })
            .collect()
    })
}
