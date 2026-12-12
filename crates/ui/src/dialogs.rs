//! Diálogos modais (renomear, tags, checksums, rename em lote, compressão,
//! abrir com, confirmações e diálogos Git) e seus structs de estado.
//!
//! Extraído de `lib.rs` (#40). A lógica de abertura/confirmação
//! (`start_*`/`apply_*`/`pump_*`) permanece em `AranduApp` em `lib.rs`;
//! aqui fica só o desenho dos modais. Os 11 campos `Option` de diálogo em
//! `AranduApp` ainda não foram unificados num enum único (fatia seguinte).

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

use arandu_core::archive;
use arandu_core::ops::{Op, OpKind};
use egui::{Key, RichText, TextStyle};

use super::git_panel::GitConfirm;
use super::util::{batch_renames, truncate_for_display, validate_batch_renames};
use super::{AranduApp, Notice, hash_row};

/// Diálogo de renomeação.
pub(super) struct RenameDialog {
    /// Pedir foco do campo de texto só no frame de abertura; depois disso
    /// o foco é do usuário (sem re-pedir a cada frame).
    pub(super) needs_focus: bool,
    pub(super) path: PathBuf,
    pub(super) name: String,
    pub(super) error: Option<String>,
}

/// Editor de tags (F4).
pub(super) struct TagEditorState {
    /// Pedir foco do campo de texto só no frame de abertura; depois disso
    /// o foco é do usuário (sem re-pedir a cada frame).
    pub(super) needs_focus: bool,
    /// Caminhos que receberão a tag digitada.
    pub(super) paths: Vec<PathBuf>,
    /// Tag em digitação.
    pub(super) input: String,
    /// Mensagem de validação da última tentativa.
    pub(super) error: Option<String>,
}

/// Hashes calculados para um arquivo.
#[derive(Clone)]
pub(super) struct FileHashes {
    pub(super) sha256: String,
    pub(super) md5: String,
}

/// Diálogo de checksums (F9).
///
/// A thread de cálculo é independente do diálogo: fechar com Esc apenas
/// descarta o resultado; o trabalho em background termina sozinho (o `send`
/// falha quando o canal é descartado e a thread encerra).
pub(super) struct ChecksumsDialog {
    pub(super) paths: Vec<PathBuf>,
    /// Resultado por arquivo, na mesma ordem de `paths`.
    pub(super) results: Vec<Option<Result<FileHashes, String>>>,
    pub(super) receiver: Option<Receiver<(usize, Result<FileHashes, String>)>>,
}

/// Diálogo de renomeação em lote (F7).
pub(super) struct BatchRenameDialog {
    /// Pedir foco do campo de texto só no frame de abertura; depois disso
    /// o foco é do usuário (sem re-pedir a cada frame).
    pub(super) needs_focus: bool,
    pub(super) paths: Vec<PathBuf>,
    pub(super) pattern: String,
    /// Renomeações em andamento em background.
    pub(super) running: bool,
    /// Resultado da última execução (mostrado no próprio modal).
    pub(super) result: Option<BatchRenameOutcome>,
    /// Cache da validação: `(padrão, caminhos, resultado)`.
    ///
    /// A validação consulta o filesystem (`exists`) e é recalculada apenas
    /// quando o padrão ou a lista de arquivos muda — não a cada frame.
    pub(super) validation_cache: Option<(String, Vec<PathBuf>, Option<String>)>,
}

/// Resultado de uma renomeação em lote.
pub(super) struct BatchRenameOutcome {
    pub(super) succeeded: usize,
    pub(super) failures: Vec<(PathBuf, String)>,
}

/// Renomeação em lote em andamento.
pub(super) struct BatchRenameJob {
    pub(super) receiver: Receiver<(BatchRenameOutcome, Vec<PathBuf>)>,
}

/// Diálogo de compressão (F8).
///
/// O nome digitado decide o formato pela extensão; o arquivo é criado no
/// diretório do painel oposto, como em cópia/movimento.
pub(super) struct CompressDialog {
    /// Pedir foco do campo de texto só no frame de abertura; depois disso
    /// o foco é do usuário (sem re-pedir a cada frame).
    pub(super) needs_focus: bool,
    pub(super) sources: Vec<PathBuf>,
    pub(super) destination_dir: PathBuf,
    pub(super) name: String,
}

/// Diálogo "Abrir com" para arquivos sem app configurado.
pub(super) struct OpenWithDialog {
    /// Pedir foco do campo de texto só no frame de abertura; depois disso
    /// o foco é do usuário (sem re-pedir a cada frame).
    pub(super) needs_focus: bool,
    /// Alvos da abertura.
    pub(super) paths: Vec<PathBuf>,
    /// Comando digitado (sem shell; placeholders `{path}`/`{paths}`).
    pub(super) command: String,
    /// Erro de validação do último envio.
    pub(super) error: Option<String>,
}

/// Diálogos modais de `AranduApp`: no máximo um aberto por vez.
///
/// Substitui os antigos campos `Option` individuais (rename, tag_editor,
/// checksums, batch_rename, compress, open_with_dialog, delete_confirm),
/// que permitiam modais empilhados. Diálogos do painel Git continuam em
/// `GitState` (branch/stash/confirm são escopo daquele painel) e o
/// quick-open mantém estado próprio (overlay de busca, não um modal).
pub(super) enum Dialog {
    DeleteConfirm(Vec<PathBuf>),
    Rename(RenameDialog),
    TagEditor(TagEditorState),
    Checksums(ChecksumsDialog),
    BatchRename(BatchRenameDialog),
    Compress(CompressDialog),
    OpenWith(OpenWithDialog),
}

impl AranduApp {
    pub(super) fn draw_dialogs(&mut self, ctx: &egui::Context) {
        let delete_paths = match &self.dialog {
            Some(Dialog::DeleteConfirm(paths)) => Some(paths.clone()),
            _ => None,
        };
        if let Some(paths) = delete_paths {
            let mut confirm = false;
            let mut cancel = false;
            let modal = egui::Modal::new(egui::Id::unique("delete-confirm")).show(ctx, |ui| {
                ui.set_min_width(380.0);
                ui.heading(rust_i18n::t!("delete_confirm_title"));
                ui.add_space(6.0);
                let body = if paths.len() == 1 {
                    let name = paths[0]
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| paths[0].display().to_string());
                    rust_i18n::t!("delete_confirm_body", name = name)
                } else {
                    rust_i18n::t!("delete_confirm_body_many", count = paths.len())
                };
                ui.label(body);
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.button(rust_i18n::t!("delete_confirm_ok")).clicked() {
                        confirm = true;
                    }
                    if ui.button(rust_i18n::t!("cancel")).clicked() {
                        cancel = true;
                    }
                });
            });
            if modal.should_close() {
                cancel = true;
            }
            if confirm {
                self.confirm_delete();
            } else if cancel {
                self.dialog = None;
            }
        }

        if let Some(mut dialog) = match self.dialog.take() {
            Some(Dialog::Rename(dialog)) => Some(dialog),
            other => {
                self.dialog = other;
                None
            }
        } {
            let mut submit = false;
            let mut cancel = false;
            let modal = egui::Modal::new(egui::Id::unique("rename-dialog")).show(ctx, |ui| {
                ui.set_min_width(380.0);
                ui.heading(rust_i18n::t!("rename_title"));
                ui.add_space(6.0);
                ui.label(rust_i18n::t!("rename_label"));
                let response = ui
                    .add(egui::TextEdit::singleline(&mut dialog.name).desired_width(f32::INFINITY));
                if dialog.needs_focus {
                    dialog.needs_focus = false;
                    response.request_focus();
                }
                if let Some(error) = &dialog.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                if ui.input(|input| input.key_pressed(Key::Enter)) {
                    submit = true;
                }
                if ui.input(|input| input.key_pressed(Key::Escape)) {
                    cancel = true;
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.button(rust_i18n::t!("rename_ok")).clicked() {
                        submit = true;
                    }
                    if ui.button(rust_i18n::t!("cancel")).clicked() {
                        cancel = true;
                    }
                });
            });
            if modal.should_close() {
                cancel = true;
            }

            if submit {
                let name = dialog.name.trim().to_owned();
                if name.is_empty() {
                    dialog.error = Some(rust_i18n::t!("rename_empty").to_string());
                    self.dialog = Some(Dialog::Rename(dialog));
                } else {
                    match self.queue.enqueue(Op::new(
                        OpKind::Rename,
                        dialog.path.clone(),
                        Some(PathBuf::from(name)),
                    )) {
                        Ok(()) => {
                            self.ops.notice = None;
                        }
                        Err(error) => {
                            let message =
                                rust_i18n::t!("op_failed", error = error.to_string()).to_string();
                            dialog.error = Some(message.clone());
                            self.ops.notice = Some(Notice::error(message));
                            self.dialog = Some(Dialog::Rename(dialog));
                        }
                    }
                }
            } else if !cancel {
                self.dialog = Some(Dialog::Rename(dialog));
            }
        }

        if let Some(mut dialog) = match self.dialog.take() {
            Some(Dialog::TagEditor(dialog)) => Some(dialog),
            other => {
                self.dialog = other;
                None
            }
        } {
            // União das tags dos alvos, usada para exibir e remover.
            let mut union = std::collections::BTreeSet::new();
            for path in &dialog.paths {
                union.extend(self.tags.tags_of(path));
            }
            let existing: Vec<String> = union.into_iter().collect();

            let mut submit = false;
            let mut cancel = false;
            let mut remove: Option<String> = None;

            let modal = egui::Modal::new(egui::Id::unique("tag-editor-dialog")).show(ctx, |ui| {
                ui.set_min_width(380.0);
                ui.heading(rust_i18n::t!("tags_title"));
                ui.add_space(6.0);
                ui.label(rust_i18n::t!("tags_targets", count = dialog.paths.len()));
                ui.add_space(6.0);

                if existing.is_empty() {
                    ui.label(
                        RichText::new(rust_i18n::t!("tags_empty"))
                            .color(ui.visuals().weak_text_color()),
                    );
                } else {
                    ui.horizontal_wrapped(|ui| {
                        for tag in &existing {
                            if ui.button(format!("{tag} ×")).clicked() {
                                remove = Some(tag.clone());
                            }
                        }
                    });
                }

                ui.add_space(8.0);
                let response = ui.add(
                    egui::TextEdit::singleline(&mut dialog.input)
                        .hint_text(rust_i18n::t!("tags_input_placeholder"))
                        .desired_width(f32::INFINITY),
                );
                if dialog.needs_focus {
                    dialog.needs_focus = false;
                    response.request_focus();
                }
                if let Some(error) = dialog.error.take() {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                if ui.input(|input| input.key_pressed(Key::Enter)) {
                    submit = true;
                }
                if ui.input(|input| input.key_pressed(Key::Escape)) {
                    cancel = true;
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.button(rust_i18n::t!("cancel")).clicked() {
                        cancel = true;
                    }
                });
            });
            if modal.should_close() {
                cancel = true;
            }

            if let Some(tag) = remove {
                for path in &dialog.paths {
                    self.tags.remove(path, &tag);
                }
                self.tags_changed();
                self.persist_tags();
            }

            if submit {
                let tag = dialog.input.trim().to_owned();
                if tag.is_empty() {
                    dialog.error = Some(rust_i18n::t!("tags_invalid").to_string());
                    self.dialog = Some(Dialog::TagEditor(dialog));
                } else {
                    let added = dialog
                        .paths
                        .iter()
                        .try_for_each(|path| self.tags.add(path, &tag));
                    if added.is_ok() {
                        self.tags_changed();
                        self.persist_tags();
                        dialog.input.clear();
                        dialog.error = None;
                    } else {
                        dialog.error = Some(rust_i18n::t!("tags_invalid").to_string());
                    }
                    self.dialog = Some(Dialog::TagEditor(dialog));
                }
            } else if !cancel {
                self.dialog = Some(Dialog::TagEditor(dialog));
            }
        }

        if let Some(mut dialog) = match self.dialog.take() {
            Some(Dialog::Compress(dialog)) => Some(dialog),
            other => {
                self.dialog = other;
                None
            }
        } {
            let mut submit = false;
            let mut cancel = false;
            let modal = egui::Modal::new(egui::Id::unique("compress-dialog")).show(ctx, |ui| {
                ui.set_min_width(420.0);
                ui.heading(rust_i18n::t!("compress_title"));
                ui.add_space(6.0);
                ui.label(rust_i18n::t!("compress_output_label"));
                let response = ui
                    .add(egui::TextEdit::singleline(&mut dialog.name).desired_width(f32::INFINITY));
                if dialog.needs_focus {
                    dialog.needs_focus = false;
                    response.request_focus();
                }
                let valid = archive::detect_format(Path::new(dialog.name.trim())).is_some();
                if !valid {
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        rust_i18n::t!("compress_invalid_extension"),
                    );
                }
                ui.label(
                    RichText::new(rust_i18n::t!(
                        "compress_destination",
                        dir = dialog.destination_dir.display().to_string()
                    ))
                    .color(ui.visuals().weak_text_color()),
                );
                if ui.input(|input| input.key_pressed(Key::Enter)) {
                    submit = true;
                }
                if ui.input(|input| input.key_pressed(Key::Escape)) {
                    cancel = true;
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(valid, egui::Button::new(rust_i18n::t!("compress_ok")))
                        .clicked()
                    {
                        submit = true;
                    }
                    if ui.button(rust_i18n::t!("cancel")).clicked() {
                        cancel = true;
                    }
                });
            });
            if modal.should_close() {
                cancel = true;
            }

            let name = dialog.name.trim().to_owned();
            if submit && archive::detect_format(Path::new(&name)).is_some() {
                self.begin_compress(dialog, name);
            } else if !cancel {
                self.dialog = Some(Dialog::Compress(dialog));
            }
        }

        if let Some(mut dialog) = match self.dialog.take() {
            Some(Dialog::OpenWith(dialog)) => Some(dialog),
            other => {
                self.dialog = other;
                None
            }
        } {
            let configured: Vec<(String, String)> = self
                .config
                .open_with
                .iter()
                .map(|(extension, command)| (extension.clone(), command.clone()))
                .collect();
            let mut submit = false;
            let mut use_default = false;
            let mut cancel = false;
            let modal = egui::Modal::new(egui::Id::unique("open-with-dialog")).show(ctx, |ui| {
                ui.set_min_width(460.0);
                ui.heading(rust_i18n::t!("open_with_title"));
                ui.add_space(6.0);
                ui.label(rust_i18n::t!(
                    "open_with_targets",
                    count = dialog.paths.len()
                ));
                if let Some(first) = dialog.paths.first() {
                    let name = first
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| first.display().to_string());
                    ui.label(RichText::new(name).color(ui.visuals().weak_text_color()));
                }
                ui.add_space(8.0);

                if !configured.is_empty() {
                    ui.label(rust_i18n::t!("open_with_configured_label"));
                    ui.horizontal_wrapped(|ui| {
                        for (extension, command) in &configured {
                            if ui
                                .button(format!(".{extension} — {command}"))
                                .on_hover_text(command)
                                .clicked()
                            {
                                dialog.command = command.clone();
                            }
                        }
                    });
                    ui.add_space(8.0);
                }

                ui.label(rust_i18n::t!("open_with_command_label"));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut dialog.command)
                        .hint_text(rust_i18n::t!("open_with_command_hint"))
                        .desired_width(f32::INFINITY),
                );
                if dialog.needs_focus {
                    dialog.needs_focus = false;
                    if dialog.error.is_none() {
                        response.request_focus();
                    }
                }
                ui.label(
                    RichText::new(rust_i18n::t!("open_with_command_help"))
                        .color(ui.visuals().weak_text_color()),
                );
                if let Some(error) = &dialog.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                if ui.input(|input| input.key_pressed(Key::Enter)) {
                    submit = true;
                }
                if ui.input(|input| input.key_pressed(Key::Escape)) {
                    cancel = true;
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.button(rust_i18n::t!("open_with_ok")).clicked() {
                        submit = true;
                    }
                    if ui
                        .button(rust_i18n::t!("open_with_system_default"))
                        .clicked()
                    {
                        use_default = true;
                    }
                    if ui.button(rust_i18n::t!("cancel")).clicked() {
                        cancel = true;
                    }
                });
            });
            if modal.should_close() {
                cancel = true;
            }

            if use_default {
                self.open_paths_default(&dialog.paths);
            } else if submit {
                let command = dialog.command.trim().to_owned();
                if command.is_empty() {
                    dialog.error = Some(rust_i18n::t!("open_with_empty_command").to_string());
                    self.dialog = Some(Dialog::OpenWith(dialog));
                } else if let Some(first) = dialog.paths.first() {
                    self.remember_open_command(first, &command);
                    self.execute_open_command(&command, &dialog.paths);
                }
            } else if !cancel {
                self.dialog = Some(Dialog::OpenWith(dialog));
            }
        }

        if let Some(dialog) = match self.dialog.take() {
            Some(Dialog::Checksums(dialog)) => Some(dialog),
            other => {
                self.dialog = other;
                None
            }
        } {
            let mut close = false;
            let modal = egui::Modal::new(egui::Id::unique("checksums-dialog")).show(ctx, |ui| {
                ui.set_min_width(640.0);
                ui.heading(rust_i18n::t!("checksums_title"));
                ui.add_space(6.0);
                egui::ScrollArea::vertical()
                    .max_height(380.0)
                    .show(ui, |ui| {
                        for (index, path) in dialog.paths.iter().enumerate() {
                            let name = path
                                .file_name()
                                .map(|name| name.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.display().to_string());
                            ui.label(RichText::new(name).strong());
                            match &dialog.results[index] {
                                None => {
                                    ui.label(
                                        RichText::new(rust_i18n::t!("checksums_computing"))
                                            .color(ui.visuals().weak_text_color()),
                                    );
                                }
                                Some(Ok(hashes)) => {
                                    hash_row(
                                        ui,
                                        &rust_i18n::t!("checksums_sha256"),
                                        &hashes.sha256,
                                    );
                                    hash_row(ui, &rust_i18n::t!("checksums_md5"), &hashes.md5);
                                }
                                Some(Err(error)) => {
                                    ui.colored_label(
                                        ui.visuals().error_fg_color,
                                        rust_i18n::t!("checksums_failed", error = error.as_str()),
                                    );
                                }
                            }
                            ui.add_space(6.0);
                        }
                    });
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.button(rust_i18n::t!("checksums_close")).clicked() {
                        close = true;
                    }
                });
            });
            if modal.should_close() {
                close = true;
            }
            if !close {
                self.dialog = Some(Dialog::Checksums(dialog));
            }
        }

        if let Some(mut dialog) = match self.dialog.take() {
            Some(Dialog::BatchRename(dialog)) => Some(dialog),
            other => {
                self.dialog = other;
                None
            }
        } {
            let renames = batch_renames(&dialog.paths, &dialog.pattern);
            // Validação (toca o filesystem) só quando padrão/lista muda;
            // frames seguintes reusam o resultado cacheado no diálogo.
            let validation = match &dialog.validation_cache {
                Some((cached_pattern, cached_paths, cached_result))
                    if *cached_pattern == dialog.pattern && *cached_paths == dialog.paths =>
                {
                    cached_result.clone()
                }
                _ => {
                    let result = validate_batch_renames(&renames);
                    dialog.validation_cache =
                        Some((dialog.pattern.clone(), dialog.paths.clone(), result.clone()));
                    result
                }
            };
            let mut submit = false;
            let mut cancel = false;

            let modal = egui::Modal::new(egui::Id::unique("batch-rename-dialog")).show(ctx, |ui| {
                ui.set_min_width(580.0);
                ui.heading(rust_i18n::t!("batch_rename_title"));
                ui.add_space(6.0);
                ui.label(rust_i18n::t!("batch_rename_pattern"));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut dialog.pattern)
                        .hint_text("{name}{ext}")
                        .desired_width(f32::INFINITY),
                );
                if dialog.needs_focus {
                    dialog.needs_focus = false;
                    response.request_focus();
                }
                ui.label(
                    RichText::new(rust_i18n::t!("batch_rename_hint"))
                        .color(ui.visuals().weak_text_color()),
                );
                ui.add_space(6.0);
                egui::ScrollArea::vertical()
                    .max_height(240.0)
                    .show(ui, |ui| {
                        for (_, current, new_name) in renames.iter().take(8) {
                            let line = format!("{current} → {}", new_name.trim());
                            ui.label(
                                RichText::new(truncate_for_display(&line, 72))
                                    .text_style(TextStyle::Monospace),
                            );
                        }
                        if renames.len() > 8 {
                            ui.label("…");
                        }
                    });
                if let Some(error) = &validation {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                if dialog.running {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(rust_i18n::t!("batch_rename_running"));
                    });
                } else if let Some(result) = &dialog.result {
                    let text = rust_i18n::t!(
                        "batch_rename_done",
                        ok => result.succeeded,
                        errors => result.failures.len()
                    );
                    if result.failures.is_empty() {
                        ui.label(text.to_string());
                    } else {
                        ui.colored_label(ui.visuals().error_fg_color, text.to_string());
                        // Mostra até 5 falhas com o arquivo e o erro do sistema.
                        for (path, error) in result.failures.iter().take(5) {
                            ui.label(
                                RichText::new(format!(
                                    "{}: {error}",
                                    truncate_for_display(&path.to_string_lossy(), 60)
                                ))
                                .text_style(TextStyle::Monospace),
                            );
                        }
                        if result.failures.len() > 5 {
                            ui.label("…");
                        }
                    }
                }
                if ui.input(|input| input.key_pressed(Key::Enter)) {
                    submit = true;
                }
                if ui.input(|input| input.key_pressed(Key::Escape)) {
                    cancel = true;
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if dialog.running || dialog.result.is_some() {
                        if ui.button(rust_i18n::t!("batch_rename_close")).clicked() {
                            cancel = true;
                        }
                    } else {
                        if ui
                            .add_enabled(
                                validation.is_none(),
                                egui::Button::new(rust_i18n::t!("batch_rename_ok")),
                            )
                            .clicked()
                        {
                            submit = true;
                        }
                        if ui.button(rust_i18n::t!("cancel")).clicked() {
                            cancel = true;
                        }
                    }
                });
            });
            if modal.should_close() {
                cancel = true;
            }

            if submit && validation.is_none() && !dialog.running && dialog.result.is_none() {
                let pairs = renames
                    .into_iter()
                    .map(|(path, _, new_name)| (path, new_name))
                    .collect();
                self.dialog = Some(Dialog::BatchRename(dialog));
                self.apply_batch_rename(pairs);
            } else if !cancel {
                self.dialog = Some(Dialog::BatchRename(dialog));
            }
        }

        if let Some(mut dialog) = self.git.branch_dialog.take() {
            let mut submit = false;
            let mut cancel = false;
            let modal = egui::Modal::new(egui::Id::unique("git-branch-dialog")).show(ctx, |ui| {
                ui.set_min_width(380.0);
                ui.heading(rust_i18n::t!("git_branch_new_title"));
                ui.add_space(6.0);
                ui.label(rust_i18n::t!("git_branch_new_label"));
                let response = ui
                    .add(egui::TextEdit::singleline(&mut dialog.name).desired_width(f32::INFINITY));
                if dialog.needs_focus {
                    dialog.needs_focus = false;
                    response.request_focus();
                }
                if let Some(error) = &dialog.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                if ui.input(|input| input.key_pressed(Key::Enter)) {
                    submit = true;
                }
                if ui.input(|input| input.key_pressed(Key::Escape)) {
                    cancel = true;
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.button(rust_i18n::t!("git_branch_create")).clicked() {
                        submit = true;
                    }
                    if ui.button(rust_i18n::t!("cancel")).clicked() {
                        cancel = true;
                    }
                });
            });
            if modal.should_close() {
                cancel = true;
            }

            if submit {
                let name = dialog.name.trim().to_owned();
                if name.is_empty() {
                    dialog.error = Some(rust_i18n::t!("git_branch_name_empty").to_string());
                    self.git.branch_dialog = Some(dialog);
                } else {
                    // Assíncrono: o diálogo permanece aberto (sem erro) até
                    // `pump_git_action` fechá-lo no sucesso ou preencher
                    // `dialog.error` na falha. Se já há mutação em voo, a
                    // tentativa é ignorada e o diálogo segue como está.
                    self.git_create_branch(&name);
                    self.git.branch_dialog = Some(dialog);
                }
            } else if !cancel {
                self.git.branch_dialog = Some(dialog);
            }
        }

        if let Some(mut dialog) = self.git.stash_dialog.take() {
            let mut submit = false;
            let mut cancel = false;
            let modal = egui::Modal::new(egui::Id::unique("git-stash-dialog")).show(ctx, |ui| {
                ui.set_min_width(380.0);
                ui.heading(rust_i18n::t!("git_stash_push_title"));
                ui.add_space(6.0);
                ui.label(rust_i18n::t!("git_stash_push_label"));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut dialog.message)
                        .hint_text(rust_i18n::t!("git_stash_push_placeholder"))
                        .desired_width(f32::INFINITY),
                );
                if dialog.needs_focus {
                    dialog.needs_focus = false;
                    response.request_focus();
                }
                if let Some(error) = &dialog.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                if ui.input(|input| input.key_pressed(Key::Enter)) {
                    submit = true;
                }
                if ui.input(|input| input.key_pressed(Key::Escape)) {
                    cancel = true;
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.button(rust_i18n::t!("git_stash_push_ok")).clicked() {
                        submit = true;
                    }
                    if ui.button(rust_i18n::t!("cancel")).clicked() {
                        cancel = true;
                    }
                });
            });
            if modal.should_close() {
                cancel = true;
            }

            if submit {
                let message = dialog.message.trim().to_owned();
                if message.is_empty() {
                    dialog.error = Some(rust_i18n::t!("git_stash_message_empty").to_string());
                    self.git.stash_dialog = Some(dialog);
                } else {
                    self.git_stash_push(&message);
                }
            } else if !cancel {
                self.git.stash_dialog = Some(dialog);
            }
        }

        if let Some(pending) = self.git.confirm.clone() {
            let mut confirm = false;
            let mut cancel = false;
            let modal = egui::Modal::new(egui::Id::unique("git-action-confirm")).show(ctx, |ui| {
                ui.set_min_width(380.0);
                match &pending {
                    GitConfirm::CheckoutBranch(name) => {
                        ui.heading(rust_i18n::t!("git_branch_checkout_title"));
                        ui.add_space(6.0);
                        ui.label(rust_i18n::t!(
                            "git_branch_checkout_body",
                            name = name.as_str()
                        ));
                    }
                    GitConfirm::DeleteBranch(name) => {
                        ui.heading(rust_i18n::t!("git_branch_delete_title"));
                        ui.add_space(6.0);
                        ui.label(rust_i18n::t!(
                            "git_branch_delete_body",
                            name = name.as_str()
                        ));
                    }
                    GitConfirm::PopStash(id) => {
                        ui.heading(rust_i18n::t!("git_stash_pop_title"));
                        ui.add_space(6.0);
                        ui.label(rust_i18n::t!("git_stash_pop_body", id = id.as_str()));
                    }
                }
                if ui.input(|input| input.key_pressed(Key::Escape)) {
                    cancel = true;
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.button(rust_i18n::t!("delete_confirm_ok")).clicked() {
                        confirm = true;
                    }
                    if ui.button(rust_i18n::t!("cancel")).clicked() {
                        cancel = true;
                    }
                });
            });
            if modal.should_close() {
                cancel = true;
            }

            if confirm {
                self.git.confirm = None;
                match pending {
                    GitConfirm::CheckoutBranch(name) => self.git_checkout(&name),
                    GitConfirm::DeleteBranch(name) => {
                        self.git_delete_branch(&name);
                    }
                    GitConfirm::PopStash(id) => self.git_stash_pop(&id),
                }
            } else if cancel {
                self.git.confirm = None;
            }
        }

        if let Some(notice) = self.git.notice.clone() {
            let mut close = false;
            let modal = egui::Modal::new(egui::Id::unique("git-notice")).show(ctx, |ui| {
                ui.set_min_width(380.0);
                ui.heading(rust_i18n::t!("git_action_failed"));
                ui.add_space(6.0);
                ui.label(notice);
                if ui.input(|input| input.key_pressed(Key::Escape)) {
                    close = true;
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.button(rust_i18n::t!("git_action_ok")).clicked() {
                        close = true;
                    }
                });
            });
            if modal.should_close() {
                close = true;
            }
            if close {
                self.git.notice = None;
            }
        }
    }
}
