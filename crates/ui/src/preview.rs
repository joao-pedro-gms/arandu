//! Estado do painel de preview: chave/cache de previews, leitura em
//! background (tipos) e construção de jobs de texto com syntax highlight.
//!
//! Extraído de `lib.rs` (#40). O trabalho pesado de preparação (highlight
//! de sintaxe, parse de CSV, decode RGBA de imagens) acontece na thread de
//! leitura via [`prepare_preview`]; a pintura (`draw_preview_*`) permanece
//! em `lib.rs` por ora e só cria textura/layouts baratos.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use arandu_core::fs::Entry;
use arandu_core::preview::{PreviewContent, PreviewError};
use egui::{Color32, FontId, text::TextFormat};
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, ThemeSet};
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

use super::util::parse_csv_row;
use super::{CSV_MAX_ROWS, MAX_HIGHLIGHT_LINES, PREVIEW_CACHE_CAP};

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
        job: Arc<egui::text::LayoutJob>,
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
            let job = build_text_job(text, syntax_name.as_deref(), dark, text_color);
            PreviewEntry::ReadyText {
                content: Arc::new(content),
                dark,
                job: Arc::new(job),
            }
        }
        PreviewContent::Json { text, .. } => {
            let job = build_text_job(text, Some("json"), dark, text_color);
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

/// Estado do painel de preview (F3).
#[derive(Default)]
pub(super) struct PreviewState {
    /// Painel visível (F3 alterna).
    pub(super) visible: bool,
    pub(super) cache: PreviewCache,
    /// Chave cuja leitura está em andamento.
    pub(super) pending: Option<PreviewKey>,
    /// Canal da leitura em background (uma por vez).
    pub(super) receiver: Option<Receiver<PreviewJobMessage>>,
    /// Sinaliza à thread anterior que a requisição foi substituída.
    pub(super) cancel: Arc<AtomicBool>,
    /// Geração da requisição atual (incrementa a cada nova leitura).
    pub(super) generation: u64,
    /// Job de highlight do preview de texto atual.
    pub(super) job: Option<(PreviewKey, bool, Arc<egui::text::LayoutJob>)>,
    /// Textura da imagem/PDF atual.
    pub(super) texture: Option<(PreviewKey, egui::TextureHandle)>,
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
pub(super) fn build_text_job(
    text: &str,
    syntax_name: Option<&str>,
    dark: bool,
    text_color: Color32,
) -> egui::text::LayoutJob {
    let base = TextFormat {
        font_id: FontId::monospace(12.0),
        color: text_color,
        ..Default::default()
    };

    let syntaxes = syntax_set();
    let syntax = syntax_name.and_then(|name| syntaxes.find_syntax_by_extension(name));
    let Some(syntax) = syntax else {
        return plain_text_job(text, base);
    };

    let themes = theme_set();
    let theme_name = if dark {
        "base16-ocean.dark"
    } else {
        "InspiredGitHub"
    };
    let Some(theme) = themes.themes.get(theme_name) else {
        return plain_text_job(text, base);
    };

    let mut job = egui::text::LayoutJob::default();
    let mut highlighter = HighlightLines::new(syntax, theme);
    for line in LinesWithEndings::from(text).take(MAX_HIGHLIGHT_LINES) {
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
    }
    job
}

pub(super) fn plain_text_job(text: &str, format: TextFormat) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    for line in text.lines().take(MAX_HIGHLIGHT_LINES) {
        job.append(line, 0.0, format.clone());
        job.append("\n", 0.0, format.clone());
    }
    job
}
