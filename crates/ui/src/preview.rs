//! Estado do painel de preview: chave/cache de previews, leitura em
//! background (tipos) e construção de jobs de texto com syntax highlight.
//!
//! Extraído de `lib.rs` (#40). O trabalho pesado de preparação (highlight
//! de sintaxe, parse de CSV, decode RGBA de imagens) acontece na thread de
//! leitura via [`prepare_preview`]; a pintura (`draw_preview_*`) permanece
//! em `lib.rs` por ora e só cria textura/layouts baratos.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use arandu_config::Action;

use arandu_core::fs::Entry;
use arandu_core::fs::format_size;
use arandu_core::preview::{
    PreviewContent, PreviewError, PreviewRequest, UnsupportedReason, hex_row,
};
use egui::{
    Align, Color32, FontId, Label, Layout, Rect, RichText, ScrollArea, Sense, Ui, UiBuilder, pos2,
    text::TextFormat, vec2,
};
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, ThemeSet};
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

use super::jobs::Job;
use super::util::{action_description, format_modified, parse_csv_row, with_alpha};
use super::{
    CSV_CELL_W, CSV_MAX_ROWS, CSV_ROW_H, HEADER_H, HEX_ROW_BYTES, MAX_HIGHLIGHT_LINES,
    PREVIEW_CACHE_CAP,
};

/// Chave de cache do preview: caminho + mtime.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct PreviewKey {
    pub(super) path: PathBuf,
    pub(super) modified: SystemTime,
}

impl PreviewKey {
    pub(super) fn for_entry(entry: &Entry) -> Self {
        Self {
            path: entry.path.clone(),
            modified: entry.modified,
        }
    }
}

/// Resultado cacheado de um preview já preparado para pintura.
///
/// O worker de leitura entrega estas variantes prontas (highlight, CSV e
/// RGBA calculados fora da UI thread); `Ready` carrega os conteúdos que não
/// precisam de preparação (Markdown, Hex, PDF, Unsupported).
#[derive(Clone)]
pub(super) enum PreviewEntry {
    Ready(Arc<PreviewContent>),
    /// Texto/JSON com o `LayoutJob` de highlight já construído.
    /// `dark` registra o tema usado na construção: se a UI trocar de tema,
    /// o desenho reconstrói o job localmente (fallback).
    ReadyText {
        content: Arc<PreviewContent>,
        dark: bool,
        /// Um `LayoutJob` por linha (renderização virtualizada).
        job: Arc<Vec<egui::text::LayoutJob>>,
    },
    /// CSV já parseado (cabeçalho + linhas limitadas).
    ReadyCsv {
        csv: Arc<CsvPreview>,
        truncated: bool,
    },
    /// Imagem já decodificada para RGBA.
    ReadyImage {
        rgba: Arc<image::RgbaImage>,
    },
    Failed(Arc<String>),
}

/// Cache LRU simples (mapa + ordem de inserção/uso).
#[derive(Default)]
pub(super) struct PreviewCache {
    pub(super) map: HashMap<PreviewKey, PreviewEntry>,
    pub(super) order: Vec<PreviewKey>,
}

impl PreviewCache {
    pub(super) fn get(&self, key: &PreviewKey) -> Option<PreviewEntry> {
        self.map.get(key).cloned()
    }

    /// Marca a chave como usada recentemente (move para o fim da ordem).
    pub(super) fn touch(&mut self, key: &PreviewKey) {
        if !self.map.contains_key(key) {
            return;
        }
        self.order.retain(|item| item != key);
        self.order.push(key.clone());
    }

    pub(super) fn insert(&mut self, key: PreviewKey, entry: PreviewEntry) {
        self.touch(&key);
        self.map.insert(key, entry);
        while self.order.len() > PREVIEW_CACHE_CAP {
            let oldest = self.order.remove(0);
            self.map.remove(&oldest);
        }
    }
}

/// CSV parseado para renderização virtualizada.
#[derive(Clone)]
pub(super) struct CsvPreview {
    pub(super) headers: Vec<String>,
    pub(super) rows: Vec<Vec<String>>,
    /// Havia mais linhas além de [`CSV_MAX_ROWS`].
    pub(super) capped: bool,
}

/// Mensagem enviada pela thread de leitura de preview (já preparados).
pub(super) type PreviewJobMessage = (u64, PreviewKey, Result<PreviewEntry, PreviewError>);

/// Parseia o texto de um CSV para [`CsvPreview`] (cabeçalho + linhas),
/// respeitando [`CSV_MAX_ROWS`]. Roda na thread de leitura, não na UI.
pub(super) fn parse_csv_preview(text: &str) -> CsvPreview {
    let mut lines = text.lines();
    match lines.next() {
        Some(header) => {
            let delimiter = if header.contains('\t') && !header.contains(',') {
                '\t'
            } else {
                ','
            };
            let mut rows: Vec<Vec<String>> = lines
                .take(CSV_MAX_ROWS + 1)
                .map(|line| parse_csv_row(line, delimiter))
                .collect();
            let capped = rows.len() > CSV_MAX_ROWS;
            rows.truncate(CSV_MAX_ROWS);
            CsvPreview {
                headers: parse_csv_row(header, delimiter),
                rows,
                capped,
            }
        }
        None => CsvPreview {
            headers: Vec::new(),
            rows: Vec::new(),
            capped: false,
        },
    }
}

/// Prepara um [`PreviewContent`] recém-lido para pintura, executando o
/// trabalho pesado (highlight, parse de CSV, decode RGBA) na thread atual
/// (o worker de leitura) em vez da UI thread.
pub(super) fn prepare_preview(
    content: PreviewContent,
    dark: bool,
    text_color: Color32,
) -> PreviewEntry {
    match &content {
        PreviewContent::Text {
            text, syntax_name, ..
        } => {
            let job = build_text_jobs(text, syntax_name.as_deref(), dark, text_color);
            PreviewEntry::ReadyText {
                content: Arc::new(content),
                dark,
                job: Arc::new(job),
            }
        }
        PreviewContent::Json { text, .. } => {
            let job = build_text_jobs(text, Some("json"), dark, text_color);
            PreviewEntry::ReadyText {
                content: Arc::new(content),
                dark,
                job: Arc::new(job),
            }
        }
        PreviewContent::Csv { text, truncated } => PreviewEntry::ReadyCsv {
            csv: Arc::new(parse_csv_preview(text)),
            truncated: *truncated,
        },
        PreviewContent::Image { image, .. } => PreviewEntry::ReadyImage {
            rgba: Arc::new(image.to_rgba8()),
        },
        _ => PreviewEntry::Ready(Arc::new(content)),
    }
}

/// Máximo de texturas de preview mantidas na GPU (LRU).
const PREVIEW_TEXTURE_CAP: usize = 8;

/// Estado do painel de preview (F3).
#[derive(Default)]
pub(super) struct PreviewState {
    /// Painel visível (F3 alterna).
    pub(super) visible: bool,
    pub(super) cache: PreviewCache,
    /// Chave cuja leitura está em andamento.
    pub(super) pending: Option<PreviewKey>,
    /// Leitura em background em andamento (uma por vez).
    pub(super) load_job: Job<PreviewJobMessage>,
    /// Sinaliza à thread anterior que a requisição foi substituída.
    pub(super) cancel: Arc<AtomicBool>,
    /// Geração da requisição atual (incrementa a cada nova leitura).
    pub(super) generation: u64,
    /// Job de highlight do preview de texto atual.
    pub(super) job: Option<(PreviewKey, bool, Arc<Vec<egui::text::LayoutJob>>)>,
    /// Texturas de imagem/PDF dos previews recentes (LRU pequeno;
    /// evita realocar a GPU ao voltar a um arquivo já exibido).
    pub(super) textures: Vec<(PreviewKey, egui::TextureHandle)>,
    /// Cache de layout/renderização do Markdown.
    pub(super) markdown_cache: egui_commonmark::CommonMarkCache,
    /// Chave renderizada no frame anterior; quando muda, o scroll volta ao topo.
    pub(super) scroll_key: Option<PreviewKey>,
}

/// Conjunto padrão de sintaxes (carregado uma única vez).
pub(super) fn syntax_set() -> &'static SyntaxSet {
    static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();
    SYNTAXES.get_or_init(SyntaxSet::load_defaults_newlines)
}

/// Temas padrão do syntect (carregados uma única vez).
pub(super) fn theme_set() -> &'static ThemeSet {
    static THEMES: OnceLock<ThemeSet> = OnceLock::new();
    THEMES.get_or_init(ThemeSet::load_defaults)
}

/// Constrói o `LayoutJob` com syntax highlight (ou monospace puro).
///
/// Limitado a [`MAX_HIGHLIGHT_LINES`] para manter o frame barato.
/// Constrói um `LayoutJob` por linha (highlight ou monospace puro), para o
/// preview de texto ser virtualizado por linhas visíveis em vez de montar/
/// medir um job único com o arquivo inteiro a cada frame.
///
/// Limitado a [`MAX_HIGHLIGHT_LINES`] para manter o frame barato.
pub(super) fn build_text_jobs(
    text: &str,
    syntax_name: Option<&str>,
    dark: bool,
    text_color: Color32,
) -> Vec<egui::text::LayoutJob> {
    let base = TextFormat {
        font_id: FontId::monospace(12.0),
        color: text_color,
        ..Default::default()
    };

    let syntaxes = syntax_set();
    let syntax = syntax_name.and_then(|name| syntaxes.find_syntax_by_extension(name));
    let Some(syntax) = syntax else {
        return plain_text_jobs(text, base);
    };

    let themes = theme_set();
    let theme_name = if dark {
        "base16-ocean.dark"
    } else {
        "InspiredGitHub"
    };
    let Some(theme) = themes.themes.get(theme_name) else {
        return plain_text_jobs(text, base);
    };

    let mut jobs = Vec::new();
    let mut highlighter = HighlightLines::new(syntax, theme);
    for line in LinesWithEndings::from(text).take(MAX_HIGHLIGHT_LINES) {
        let mut job = egui::text::LayoutJob::default();
        match highlighter.highlight_line(line, syntaxes) {
            Ok(ranges) => {
                for (style, piece) in ranges {
                    job.append(
                        piece,
                        0.0,
                        TextFormat {
                            font_id: FontId::monospace(12.0),
                            color: Color32::from_rgb(
                                style.foreground.r,
                                style.foreground.g,
                                style.foreground.b,
                            ),
                            italics: style.font_style.contains(FontStyle::ITALIC),
                            ..Default::default()
                        },
                    );
                }
            }
            Err(_) => job.append(line, 0.0, base.clone()),
        }
        jobs.push(job);
    }
    jobs
}

fn plain_text_jobs(text: &str, format: TextFormat) -> Vec<egui::text::LayoutJob> {
    text.lines()
        .take(MAX_HIGHLIGHT_LINES)
        .map(|line| {
            let mut job = egui::text::LayoutJob::default();
            job.append(line, 0.0, format.clone());
            job.append("\n", 0.0, format.clone());
            job
        })
        .collect()
}

impl super::AranduApp {
    /// Drena o resultado da leitura de preview em background.
    pub(super) fn pump_preview(&mut self) {
        let Some((generation, key, result)) = self.preview.load_job.poll() else {
            return;
        };
        // Resposta de uma requisição já substituída: descarta.
        if generation != self.preview.generation {
            return;
        }
        if self.preview.pending.as_ref() == Some(&key) {
            self.preview.pending = None;
        }
        let entry = match result {
            Ok(entry) => entry,
            Err(error) => PreviewEntry::Failed(Arc::new(error.to_string())),
        };
        self.preview.cache.insert(key, entry);
    }

    /// Dispara (se necessário) a leitura do item focado.
    ///
    /// Diretórios não são lidos: o painel mostra apenas o card de metadados.
    pub(super) fn ensure_preview(
        &mut self,
        entry: Option<&Entry>,
        dark: bool,
        text_color: Color32,
    ) {
        let Some(entry) = entry else {
            return;
        };
        if entry.is_dir {
            return;
        }

        let key = PreviewKey::for_entry(entry);
        if self.preview.cache.get(&key).is_some() {
            self.preview.cache.touch(&key);
            return;
        }
        if self.preview.pending.as_ref() == Some(&key) {
            return;
        }

        // Cancela a leitura anterior: navegar rápido não deve empilhar threads
        // nem deixar resultados obsoletos chegarem ao cache.
        self.preview.cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.preview.cancel = Arc::clone(&cancel);
        self.preview.generation = self.preview.generation.wrapping_add(1);
        let generation = self.preview.generation;

        self.preview.pending = Some(key.clone());

        let request = PreviewRequest {
            path: entry.path.clone(),
            size_hint: entry.size,
        };
        // Preview é leitura pura: não passa pela fila de operações.
        // O job substitui o anterior: a thread cancelada termina sozinha
        // quando o envio falha no canal descartado.
        self.preview.load_job.spawn_streaming(move |sender| {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let result = request
                .load()
                .map(|content| prepare_preview(content, dark, text_color));
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let _ = sender.send((generation, key, result));
        });
    }
    /// Desenha o painel de preview completo (header + corpo).
    pub(super) fn draw_preview(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        entry: Option<&Entry>,
        visuals: &egui::Visuals,
    ) {
        ui.painter().rect_filled(rect, 0.0, visuals.faint_bg_color);

        let inner = Rect::from_min_max(
            pos2(rect.left() + 8.0, rect.top()),
            pos2(rect.right() - 8.0, rect.bottom()),
        );
        // Hint do painel: binding efetivo (respeita preset/overrides) + descrição.
        let toggle_hint = self
            .keymap
            .effective(Action::TogglePreview)
            .into_iter()
            .next()
            .map(|binding| format!("{binding} {}", action_description(Action::TogglePreview)));
        let kind_label = entry.and_then(|entry| self.preview_kind_label(entry));
        ui.scope_builder(UiBuilder::new().max_rect(inner), |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let header = ui.allocate_ui_with_layout(
                vec2(ui.available_width(), HEADER_H),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.label(RichText::new(rust_i18n::t!("preview_title")).strong());
                    if let Some(kind) = &kind_label {
                        ui.label(
                            RichText::new("·")
                                .size(12.5)
                                .color(visuals.weak_text_color()),
                        );
                        ui.label(
                            RichText::new(kind)
                                .size(12.5)
                                .color(visuals.weak_text_color()),
                        );
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if let Some(hint) = &toggle_hint {
                            ui.label(
                                RichText::new(hint)
                                    .size(12.5)
                                    .color(visuals.weak_text_color()),
                            );
                        }
                    });
                },
            );
            ui.painter().hline(
                header.response.rect.x_range(),
                header.response.rect.bottom(),
                visuals.widgets.noninteractive.bg_stroke,
            );

            let body =
                Rect::from_min_max(pos2(inner.left(), header.response.rect.bottom()), inner.max);
            self.draw_preview_body(ui, body, entry, visuals);
        });

        ui.painter().vline(
            rect.left(),
            rect.y_range(),
            visuals.widgets.noninteractive.bg_stroke,
        );
    }

    pub(super) fn draw_preview_body(
        &mut self,
        ui: &mut Ui,
        body: Rect,
        entry: Option<&Entry>,
        visuals: &egui::Visuals,
    ) {
        let Some(entry) = entry else {
            draw_preview_empty(ui, body, visuals);
            return;
        };

        // Diretórios: apenas metadados (tamanho indisponível).
        if entry.is_dir {
            ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
                draw_preview_metadata(ui, entry);
            });
            return;
        }

        let key = PreviewKey::for_entry(entry);
        // Ao trocar de arquivo, os ScrollAreas do preview devem voltar ao topo.
        // Dentro do mesmo arquivo o scroll é preservado.
        let reset_scroll = self.preview.scroll_key.as_ref() != Some(&key);
        if reset_scroll {
            self.preview.scroll_key = Some(key.clone());
        }
        match self.preview.cache.get(&key) {
            Some(PreviewEntry::ReadyText {
                content,
                dark: job_dark,
                job,
            }) => match &*content {
                PreviewContent::Text {
                    text,
                    truncated,
                    syntax_name,
                } => {
                    self.draw_preview_text(
                        ui,
                        body,
                        &key,
                        text,
                        *truncated,
                        syntax_name.as_deref(),
                        reset_scroll,
                        Some((job_dark, &job)),
                    );
                }
                PreviewContent::Json { text, truncated } => {
                    self.draw_preview_text(
                        ui,
                        body,
                        &key,
                        text,
                        *truncated,
                        Some("json"),
                        reset_scroll,
                        Some((job_dark, &job)),
                    );
                }
                _ => {
                    draw_preview_centered(ui, body, rust_i18n::t!("preview_loading"), visuals);
                }
            },
            Some(PreviewEntry::ReadyCsv { csv, truncated }) => {
                self.draw_preview_csv(ui, body, &csv, truncated, reset_scroll);
            }
            Some(PreviewEntry::ReadyImage { rgba }) => {
                self.draw_preview_image(ui, body, &key, &rgba, visuals);
            }
            Some(PreviewEntry::Ready(content)) => match &*content {
                PreviewContent::Text {
                    text,
                    truncated,
                    syntax_name,
                } => {
                    self.draw_preview_text(
                        ui,
                        body,
                        &key,
                        text,
                        *truncated,
                        syntax_name.as_deref(),
                        reset_scroll,
                        None,
                    );
                }
                PreviewContent::Markdown { text, truncated } => {
                    self.draw_preview_markdown(ui, body, text, *truncated, reset_scroll);
                }
                PreviewContent::Hex {
                    bytes, truncated, ..
                } => {
                    self.draw_preview_hex(ui, body, bytes, *truncated, reset_scroll);
                }
                PreviewContent::Csv { text, truncated } => {
                    let parsed = parse_csv_preview(text);
                    self.draw_preview_csv(ui, body, &parsed, *truncated, reset_scroll);
                }
                PreviewContent::Json { text, truncated } => {
                    self.draw_preview_text(
                        ui,
                        body,
                        &key,
                        text,
                        *truncated,
                        Some("json"),
                        reset_scroll,
                        None,
                    );
                }
                PreviewContent::Image { image, .. } => {
                    let rgba = image.to_rgba8();
                    self.draw_preview_rgba(ui, body, &key, &rgba, visuals);
                }
                PreviewContent::Pdf { page, .. } => {
                    self.draw_preview_rgba(ui, body, &key, page, visuals);
                }
                PreviewContent::Unsupported { reason } => {
                    ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
                        draw_preview_metadata(ui, entry);
                        ui.add_space(10.0);
                        ui.label(
                            RichText::new(rust_i18n::t!("preview_unavailable"))
                                .color(visuals.warn_fg_color),
                        );
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new(preview_reason(*reason)).color(visuals.weak_text_color()),
                        );
                    });
                }
            },
            Some(PreviewEntry::Failed(error)) => {
                ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
                    draw_preview_metadata(ui, entry);
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new(rust_i18n::t!("preview_unavailable"))
                            .color(visuals.warn_fg_color),
                    );
                    ui.add_space(2.0);
                    ui.label(RichText::new(error.as_str()).color(visuals.weak_text_color()));
                });
            }
            None => {
                draw_preview_centered(ui, body, rust_i18n::t!("preview_loading"), visuals);
            }
        }
    }

    // Parâmetros de renderização são explícitos para manter o fluxo do preview
    // legível; agrupar em struct só criaria ruído aqui.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_preview_text(
        &mut self,
        ui: &mut Ui,
        body: Rect,
        key: &PreviewKey,
        text: &str,
        truncated: bool,
        syntax_name: Option<&str>,
        reset_scroll: bool,
        prebuilt: Option<(bool, &Arc<Vec<egui::text::LayoutJob>>)>,
    ) {
        let dark = ui.visuals().dark_mode;
        let text_color = ui.visuals().text_color();
        // Job preparado no worker quando o tema não mudou desde o spawn;
        // troca de tema reconstrói localmente (caminho anterior).
        let job = match prebuilt {
            Some((job_dark, job)) if job_dark == dark => Arc::clone(job),
            _ => match &self.preview.job {
                Some((cached_key, cached_dark, cached_job))
                    if cached_key == key && *cached_dark == dark =>
                {
                    Arc::clone(cached_job)
                }
                _ => {
                    let job = Arc::new(build_text_jobs(text, syntax_name, dark, text_color));
                    self.preview.job = Some((key.clone(), dark, Arc::clone(&job)));
                    job
                }
            },
        };

        ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
            if truncated {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(rust_i18n::t!("preview_truncated"))
                        .size(12.5)
                        .color(ui.visuals().warn_fg_color),
                );
                ui.add_space(4.0);
            }
            let mut area = ScrollArea::both()
                .id_salt("preview-text")
                .auto_shrink([false, false]);
            if reset_scroll {
                area = area
                    .vertical_scroll_offset(0.0)
                    .horizontal_scroll_offset(0.0);
            }
            // Virtualizado por linhas: só as linhas visíveis são medidas/
            // montadas por frame (o job inteiro custaria O(n) por frame).
            let row_h = ui.text_style_height(&egui::TextStyle::Monospace);
            area.show_rows(ui, row_h, job.len(), |ui, range| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                for index in range {
                    ui.add(Label::new(job[index].clone()).selectable(false));
                }
            });
        });
    }

    /// Rótulo do tipo detectado exibido no header do painel.
    pub(super) fn preview_kind_label(&self, entry: &Entry) -> Option<String> {
        if entry.is_dir {
            return Some(rust_i18n::t!("preview_kind_directory").to_string());
        }
        let key = PreviewKey::for_entry(entry);
        let cached = self.preview.cache.get(&key)?;
        let content_label = |content: &PreviewContent| match content {
            PreviewContent::Text { .. } => Some(rust_i18n::t!("preview_kind_text").to_string()),
            PreviewContent::Markdown { .. } => {
                Some(rust_i18n::t!("preview_kind_markdown").to_string())
            }
            PreviewContent::Hex { .. } => Some(rust_i18n::t!("preview_kind_hex").to_string()),
            PreviewContent::Csv { .. } => Some(rust_i18n::t!("preview_kind_csv").to_string()),
            PreviewContent::Json { .. } => Some(rust_i18n::t!("preview_kind_json").to_string()),
            PreviewContent::Image { .. } => Some(rust_i18n::t!("preview_kind_image").to_string()),
            PreviewContent::Pdf { page_count, .. } => Some(format!(
                "{} — {}",
                rust_i18n::t!("preview_kind_pdf"),
                rust_i18n::t!("preview_pdf_pages", count => *page_count)
            )),
            PreviewContent::Unsupported { .. } => None,
        };
        match &cached {
            PreviewEntry::Ready(content) | PreviewEntry::ReadyText { content, .. } => {
                content_label(content)
            }
            PreviewEntry::ReadyCsv { .. } => Some(rust_i18n::t!("preview_kind_csv").to_string()),
            PreviewEntry::ReadyImage { .. } => {
                Some(rust_i18n::t!("preview_kind_image").to_string())
            }
            PreviewEntry::Failed(_) => None,
        }
    }

    pub(super) fn draw_preview_markdown(
        &mut self,
        ui: &mut Ui,
        body: Rect,
        text: &str,
        truncated: bool,
        reset_scroll: bool,
    ) {
        let cache = &mut self.preview.markdown_cache;
        ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
            if truncated {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(rust_i18n::t!("preview_truncated"))
                        .size(12.5)
                        .color(ui.visuals().warn_fg_color),
                );
            }
            let mut area = ScrollArea::vertical()
                .id_salt("preview-markdown")
                .auto_shrink([false, false]);
            if reset_scroll {
                area = area.vertical_scroll_offset(0.0);
            }
            area.show(ui, |ui| {
                ui.add_space(4.0);
                egui_commonmark::CommonMarkViewer::new().show(ui, cache, text);
                ui.add_space(8.0);
            });
        });
    }

    pub(super) fn draw_preview_hex(
        &mut self,
        ui: &mut Ui,
        body: Rect,
        bytes: &[u8],
        truncated: bool,
        reset_scroll: bool,
    ) {
        ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
            if truncated {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(rust_i18n::t!("preview_truncated"))
                        .size(12.5)
                        .color(ui.visuals().warn_fg_color),
                );
            }
            let row_height = ui.text_style_height(&egui::TextStyle::Monospace);
            let rows = bytes.len().div_ceil(HEX_ROW_BYTES);
            let weak_color = ui.visuals().weak_text_color();
            let mut area = ScrollArea::vertical()
                .id_salt("preview-hex")
                .auto_shrink([false, false]);
            if reset_scroll {
                area = area.vertical_scroll_offset(0.0);
            }
            area.show_rows(ui, row_height, rows, |ui, row_range| {
                for row in row_range {
                    let offset = row * HEX_ROW_BYTES;
                    let end = (offset + HEX_ROW_BYTES).min(bytes.len());
                    let (offset_text, hex_text, ascii_text) = hex_row(offset, &bytes[offset..end]);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        ui.label(RichText::new(offset_text).monospace().color(weak_color));
                        ui.label(RichText::new(hex_text).monospace());
                        ui.label(RichText::new(ascii_text).monospace().color(weak_color));
                    });
                }
            });
        });
    }

    pub(super) fn draw_preview_csv(
        &mut self,
        ui: &mut Ui,
        body: Rect,
        parsed: &CsvPreview,
        truncated: bool,
        reset_scroll: bool,
    ) {
        // O parse roda na thread de leitura (ver prepare_preview); o desenho
        // é virtualizado e não depende do número total de linhas.

        ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
            if truncated {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(rust_i18n::t!("preview_truncated"))
                        .size(12.5)
                        .color(ui.visuals().warn_fg_color),
                );
            }
            // Linha 0 = cabeçalho; demais = registros.
            let total = parsed.rows.len() + 1;
            let mut area = ScrollArea::both()
                .id_salt("preview-csv")
                .auto_shrink([false, false]);
            if reset_scroll {
                area = area
                    .vertical_scroll_offset(0.0)
                    .horizontal_scroll_offset(0.0);
            }
            area.show_rows(ui, CSV_ROW_H, total, |ui, range| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                for row_index in range {
                    ui.horizontal(|ui| {
                        if row_index == 0 {
                            for field in &parsed.headers {
                                csv_cell(ui, field, true, ui.visuals().strong_text_color());
                            }
                        } else if let Some(row) = parsed.rows.get(row_index - 1) {
                            for field in row {
                                csv_cell(ui, field, false, ui.visuals().text_color());
                            }
                        }
                    });
                }
            });
            if parsed.capped {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(rust_i18n::t!("preview_csv_limit", count => CSV_MAX_ROWS))
                        .size(12.5)
                        .color(ui.visuals().warn_fg_color),
                );
            }
        });
    }

    pub(super) fn draw_preview_image(
        &mut self,
        ui: &mut Ui,
        body: Rect,
        key: &PreviewKey,
        rgba: &image::RgbaImage,
        visuals: &egui::Visuals,
    ) {
        // O decode para RGBA roda na thread de leitura (ver prepare_preview);
        // aqui só a textura (cacheada por chave em draw_preview_rgba).
        self.draw_preview_rgba(ui, body, key, rgba, visuals);
    }

    pub(super) fn draw_preview_rgba(
        &mut self,
        ui: &mut Ui,
        body: Rect,
        key: &PreviewKey,
        rgba: &image::RgbaImage,
        _visuals: &egui::Visuals,
    ) {
        let texture = match self
            .preview
            .textures
            .iter()
            .position(|(cached_key, _)| cached_key == key)
        {
            Some(position) => {
                // Toque LRU: move para o fim (mais recente).
                let item = self.preview.textures.remove(position);
                let handle = item.1.clone();
                self.preview.textures.push(item);
                handle
            }
            None => {
                let color = egui::ColorImage::from_rgba_unmultiplied(
                    [rgba.width() as usize, rgba.height() as usize],
                    rgba.as_raw(),
                );
                let version = key
                    .modified
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |duration| duration.as_nanos());
                let texture = ui.ctx().load_texture(
                    format!("preview:{}:{version}", key.path.display()),
                    color,
                    egui::TextureOptions::LINEAR,
                );
                self.preview.textures.push((key.clone(), texture.clone()));
                while self.preview.textures.len() > PREVIEW_TEXTURE_CAP {
                    // Descartar o handle libera a textura na GPU.
                    let _evicted = self.preview.textures.remove(0);
                }
                texture
            }
        };

        let available = body.size() - vec2(0.0, 8.0);
        let width = rgba.width() as f32;
        let height = rgba.height() as f32;
        let scale = (available.x / width)
            .min(available.y / height)
            .clamp(0.01, 1.0);
        let size = vec2(width * scale, height * scale);

        ui.scope_builder(
            UiBuilder::new()
                .max_rect(body)
                .layout(Layout::centered_and_justified(egui::Direction::TopDown)),
            |ui| {
                ui.add(egui::Image::new(egui::load::SizedTexture::new(
                    texture.id(),
                    size,
                )));
            },
        );
    }
}

/// Card de metadados usado por diretórios, binários e erros de leitura.
pub(super) fn draw_preview_metadata(ui: &mut Ui, entry: &Entry) {
    ui.add_space(8.0);
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(&entry.name).size(15.0).strong());
        ui.add_space(4.0);
        let weak = ui.visuals().weak_text_color();
        let size = if entry.is_dir {
            String::from("—")
        } else {
            format_size(entry.size)
        };
        ui.label(
            RichText::new(format!("{}: {size}", rust_i18n::t!("preview_size")))
                .size(12.5)
                .color(weak),
        );
        ui.label(
            RichText::new(format!(
                "{}: {}",
                rust_i18n::t!("preview_modified"),
                format_modified(entry.modified)
            ))
            .size(12.5)
            .color(weak),
        );
    });
}
/// Empty state do preview: ícone e dica central em texto fraco.
pub(super) fn draw_preview_empty(ui: &mut Ui, body: Rect, visuals: &egui::Visuals) {
    ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
        ui.vertical_centered(|ui| {
            ui.add_space((body.height() / 2.0 - 44.0).max(8.0));
            ui.label(
                RichText::new("🗋")
                    .size(36.0)
                    .color(with_alpha(visuals.weak_text_color(), 140)),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(rust_i18n::t!("preview_empty"))
                    .size(13.0)
                    .color(visuals.weak_text_color()),
            );
        });
    });
}
pub(super) fn draw_preview_centered(
    ui: &mut Ui,
    body: Rect,
    text: impl Into<String>,
    visuals: &egui::Visuals,
) {
    ui.scope_builder(
        UiBuilder::new()
            .max_rect(body)
            .layout(Layout::centered_and_justified(egui::Direction::TopDown)),
        |ui| {
            ui.label(RichText::new(text.into()).color(visuals.weak_text_color()));
        },
    );
}

pub(super) fn preview_reason(reason: UnsupportedReason) -> String {
    let key = match reason {
        UnsupportedReason::Directory => "preview_reason_directory",
        UnsupportedReason::Binary => "preview_reason_binary",
        UnsupportedReason::TooLarge => "preview_reason_too_large",
        UnsupportedReason::Pdf => "preview_reason_pdf",
    };
    rust_i18n::t!(key).to_string()
}
/// Célula de largura fixa do preview CSV (mantém colunas alinhadas).
pub(super) fn csv_cell(ui: &mut Ui, field: &str, strong: bool, color: Color32) {
    let mut rich = RichText::new(if field.is_empty() { " " } else { field })
        .size(12.5)
        .color(color);
    if strong {
        rich = rich.strong();
    }
    let response = ui.add_sized(
        vec2(CSV_CELL_W, CSV_ROW_H),
        Label::new(rich).truncate().sense(Sense::hover()),
    );
    response.on_hover_text(field);
}
