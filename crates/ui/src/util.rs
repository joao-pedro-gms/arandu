//! Utilidades puras da UI: formatação, cores, descrições localizadas,
//! batch rename, open-with e afins.
//!
//! Extraído de `lib.rs` (#40) — funções sem estado da aplicação. A pintura
//! egui (`draw_*`) permanece junto às superfícies donas; o estado continua
//! concentrado em `AranduApp` por ora.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use arandu_config::{Action, Theme};
use arandu_core::batch::apply_pattern;
use arandu_git::{FileStatus, GitError};
use egui::{Color32, Key};

use super::Notice;

/// Encurta um nome longo para a célula da grade com elipse no meio.
///
/// O limite de 26 caracteres corresponde a duas linhas de ~13 caracteres na
/// largura de uma célula; nomes menores passam intactos.
pub(super) fn compact_grid_name(name: &str) -> String {
    const MAX_CHARS: usize = 26;
    let count = name.chars().count();
    if count <= MAX_CHARS {
        return name.to_owned();
    }
    let keep = MAX_CHARS.saturating_sub(1);
    let head = keep.div_ceil(2);
    let tail = keep - head;
    let start: String = name.chars().take(head).collect();
    let end: String = name.chars().skip(count - tail).collect();
    format!("{start}…{end}")
}

/// Mensagem centralizada (carregando / nenhum item focado).
/// Símbolo curto do estado de um arquivo no painel Git.
pub(super) fn status_glyph(status: FileStatus) -> &'static str {
    match status {
        FileStatus::Added => "A",
        FileStatus::Modified => "M",
        FileStatus::Deleted => "D",
        FileStatus::Renamed => "R",
    }
}

/// Divide uma linha CSV/TSV em campos, tratando aspas duplas básicas.
pub(super) fn parse_csv_row(line: &str, delimiter: char) -> Vec<String> {
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if quoted {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                }
            } else {
                field.push(ch);
            }
        } else if ch == '"' && field.is_empty() {
            quoted = true;
        } else if ch == delimiter {
            fields.push(std::mem::take(&mut field));
        } else {
            field.push(ch);
        }
    }
    fields.push(field);
    fields
}

/// Converte um erro tipado do backend Git em mensagem localizada para a UI.
///
/// O `Display` de [`GitError`] é em português e não passa pelo catálogo de
/// traduções; aqui cada variante vira uma chave i18n.
pub(super) fn git_error_text(error: &GitError) -> String {
    match error {
        GitError::NotARepository => rust_i18n::t!("git_not_a_repo").to_string(),
        GitError::NoWorktree => rust_i18n::t!("git_error_no_worktree").to_string(),
        GitError::PathOutsideRepository(path) => {
            rust_i18n::t!("git_error_path_outside", path = path.display().to_string()).to_string()
        }
        GitError::InvalidPath(path) => {
            rust_i18n::t!("git_error_invalid_path", path = path.display().to_string()).to_string()
        }
        GitError::EmptyMessage => rust_i18n::t!("git_error_empty_message").to_string(),
        GitError::NothingStaged => rust_i18n::t!("git_error_nothing_staged").to_string(),
        GitError::InvalidBranchName(name) => {
            rust_i18n::t!("git_error_invalid_branch", name = name.as_str()).to_string()
        }
        GitError::BranchNotFound(name) => {
            rust_i18n::t!("git_error_branch_not_found", name = name.as_str()).to_string()
        }
        GitError::BranchAlreadyExists(name) => {
            rust_i18n::t!("git_error_branch_exists", name = name.as_str()).to_string()
        }
        GitError::CurrentBranch(name) => {
            rust_i18n::t!("git_error_current_branch", name = name.as_str()).to_string()
        }
        GitError::DirtyWorktree => rust_i18n::t!("git_error_dirty_worktree").to_string(),
        GitError::NothingToStash => rust_i18n::t!("git_error_nothing_to_stash").to_string(),
        GitError::StashNotFound(id) => {
            rust_i18n::t!("git_error_stash_not_found", id = id.as_str()).to_string()
        }
        GitError::Gix(message) => {
            rust_i18n::t!("git_error_generic", error = message.as_str()).to_string()
        }
        GitError::Io(error) => rust_i18n::t!("git_error_io", error = error.to_string()).to_string(),
    }
}

/// Cor accent configurada, com fallback para a cor de destaque do tema.
pub(super) fn accent_color(theme: &Theme, visuals: &egui::Visuals) -> Color32 {
    parse_hex_color(&theme.accent).unwrap_or(visuals.selection.bg_fill)
}

/// Texto secundário, atenuado a 60% quando o painel está inativo.
pub(super) fn secondary_color(visuals: &egui::Visuals, active: bool) -> Color32 {
    let color = visuals.weak_text_color();
    if active {
        color
    } else {
        with_alpha(color, 153)
    }
}

pub(super) fn breadcrumb_color(active: bool, accent: Color32) -> Color32 {
    if active {
        accent
    } else {
        with_alpha(accent, 153)
    }
}

/// Segmentos visíveis do breadcrumb, evitando estourar a largura mínima.
pub(super) fn visible_breadcrumb(ancestors: &[PathBuf]) -> Vec<PathBuf> {
    const MAX_SEGMENTS: usize = 4;
    if ancestors.len() <= MAX_SEGMENTS {
        return ancestors.to_vec();
    }
    let mut visible = Vec::with_capacity(MAX_SEGMENTS);
    visible.push(ancestors[0].clone());
    visible.extend_from_slice(&ancestors[ancestors.len() - (MAX_SEGMENTS - 1)..]);
    visible
}

pub(super) fn breadcrumb_label(path: &Path) -> String {
    let raw = match path.file_name().and_then(|name| name.to_str()) {
        Some(name) => name.to_owned(),
        None => path.display().to_string(),
    };
    const MAX_CHARS: usize = 20;
    if raw.chars().count() <= MAX_CHARS {
        raw
    } else {
        let mut short: String = raw.chars().take(MAX_CHARS - 3).collect();
        short.push_str("...");
        short
    }
}

/// Formata `SystemTime` como `YYYY-MM-DD HH:MM` em UTC (locale-independente).
pub(super) fn format_modified(time: SystemTime) -> String {
    let Ok(duration) = time.duration_since(UNIX_EPOCH) else {
        return String::from("-");
    };
    let secs = duration.as_secs();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        rem / 3600,
        (rem % 3600) / 60
    )
}

/// Converte dias desde 1970-01-01 em (ano, mês, dia) — algoritmo de Hinnant.
pub(super) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// Substitui apenas o alpha, preservando RGB.
pub(super) fn with_alpha(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

/// Mistura `from` em direção a `to` por `amount` (0..=1).
pub(super) fn mix_color(from: Color32, to: Color32, amount: f32) -> Color32 {
    let t = amount.clamp(0.0, 1.0);
    let blend = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
    Color32::from_rgb(
        blend(from.r(), to.r()),
        blend(from.g(), to.g()),
        blend(from.b(), to.b()),
    )
}

/// Converte um `Key` do egui no nome usado pelo keymap.
pub(super) fn key_name(key: Key) -> String {
    match key {
        Key::Num0 => "0".to_owned(),
        Key::Num1 => "1".to_owned(),
        Key::Num2 => "2".to_owned(),
        Key::Num3 => "3".to_owned(),
        Key::Num4 => "4".to_owned(),
        Key::Num5 => "5".to_owned(),
        Key::Num6 => "6".to_owned(),
        Key::Num7 => "7".to_owned(),
        Key::Num8 => "8".to_owned(),
        Key::Num9 => "9".to_owned(),
        other => format!("{other:?}"),
    }
}

/// Diretório home do usuário, com fallback para o diretório atual.
pub(super) fn home_directory() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Descrição i18n curta de uma ação (usada nos hints e no cheatsheet).
pub(super) fn action_description(action: Action) -> String {
    let key = match action {
        Action::TogglePreview => "action_toggle_preview",
        Action::ToggleGitPanel => "action_toggle_git_panel",
        Action::TogglePanel => "action_toggle_panel",
        Action::NavigateUp => "action_navigate_up",
        Action::NavigateDown => "action_navigate_down",
        Action::Enter => "action_enter",
        Action::GoBack => "action_go_back",
        Action::Copy => "action_copy",
        Action::Move => "action_move",
        Action::Rename => "action_rename",
        Action::Delete => "action_delete",
        Action::Undo => "action_undo",
        Action::CycleTheme => "action_cycle_theme",
        Action::Quit => "action_quit",
        Action::ShowHints => "action_show_hints",
        Action::TagFiles => "action_tag_files",
        Action::Checksums => "action_checksums",
        Action::BatchRename => "action_batch_rename",
        Action::Compress => "action_compress",
        Action::Extract => "action_extract",
        Action::ToggleViewMode => "action_toggle_view_mode",
        Action::ToggleQuickOpen => "action_toggle_quick_open",
        Action::ToggleGitLog => "action_toggle_git_log",
        Action::OpenWith => "action_open_with",
        Action::OpenWithDefault => "action_open_with_default",
    };
    rust_i18n::t!(key).into_owned()
}

/// Calcula os novos nomes de uma seleção para pré-visualização.
///
/// Devolve `(caminho, nome atual, novo nome)` na ordem recebida.
pub(super) fn batch_renames(paths: &[PathBuf], pattern: &str) -> Vec<(PathBuf, String, String)> {
    let total = paths.len();
    paths
        .iter()
        .enumerate()
        .map(|(index, path)| {
            let current = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let name = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default();
            let ext = path
                .extension()
                .map(|ext| format!(".{}", ext.to_string_lossy()))
                .unwrap_or_default();
            let new_name = apply_pattern(pattern, &name, &ext, index + 1, total);
            (path.clone(), current, new_name)
        })
        .collect()
}

/// Valida os novos nomes antes de executar: vazio, fora do diretório,
/// duplicado ou conflitante com um arquivo existente.
pub(super) fn validate_batch_renames(renames: &[(PathBuf, String, String)]) -> Option<String> {
    let mut seen = BTreeSet::new();
    for (path, current, new_name) in renames {
        let new_name = new_name.trim();
        if new_name.is_empty() {
            return Some(rust_i18n::t!("batch_rename_empty").to_string());
        }
        let mut components = Path::new(new_name).components();
        let valid = matches!(components.next(), Some(std::path::Component::Normal(_)))
            && components.next().is_none();
        if !valid {
            return Some(rust_i18n::t!("batch_rename_invalid").to_string());
        }
        if new_name != current
            && let Some(parent) = path.parent()
            && parent.join(new_name).exists()
        {
            return Some(rust_i18n::t!("batch_rename_exists", name = new_name).to_string());
        }
        if !seen.insert(new_name.to_owned()) {
            return Some(rust_i18n::t!("batch_rename_duplicate", name = new_name).to_string());
        }
    }
    None
}

/// Constrói as invocações de um comando de `[open_with]`.
///
/// O comando é dividido em argv por espaços em branco (não há shell, então
/// metacaracteres como `|`, `>`, `*` e variáveis não são interpretados).
/// `{path}` é substituído por um arquivo, gerando uma invocação por caminho;
/// `{paths}` é substituído por todos os caminhos na mesma invocação. Sem
/// placeholder, os caminhos são anexados ao final dos argumentos.
pub(super) fn build_open_invocations(
    command: &str,
    paths: &[PathBuf],
) -> Result<Vec<(String, Vec<String>)>, String> {
    let mut tokens = command.split_whitespace().map(str::to_owned);
    let program = tokens
        .next()
        .ok_or_else(|| rust_i18n::t!("open_with_empty_command").to_string())?;
    let args: Vec<String> = tokens.collect();

    if args.iter().any(|arg| arg.contains("{paths}")) {
        let joined = paths
            .iter()
            .map(|path| path.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
        let mut expanded = Vec::new();
        for arg in &args {
            if arg == "{paths}" {
                expanded.extend(paths.iter().map(|path| path.to_string_lossy().into_owned()));
            } else {
                expanded.push(arg.replace("{paths}", &joined));
            }
        }
        return Ok(vec![(program, expanded)]);
    }

    if args.iter().any(|arg| arg.contains("{path}")) {
        let mut invocations = Vec::with_capacity(paths.len());
        for path in paths {
            let path_text = path.to_string_lossy();
            let expanded = args
                .iter()
                .map(|arg| arg.replace("{path}", &path_text))
                .collect();
            invocations.push((program.clone(), expanded));
        }
        return Ok(invocations);
    }

    let mut expanded = args;
    expanded.extend(paths.iter().map(|path| path.to_string_lossy().into_owned()));
    Ok(vec![(program, expanded)])
}

/// Extrai o nome-base de um arquivo de compressão, removendo a extensão.
pub(super) fn archive_stem(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let lower = name.to_ascii_lowercase();
    let stem = [".tar.gz", ".tgz", ".zip", ".tar"]
        .iter()
        .find_map(|suffix| {
            lower
                .strip_suffix(suffix)
                .map(|prefix| &name[..prefix.len()])
        })
        .unwrap_or(&name);
    if stem.is_empty() {
        "extracted".to_owned()
    } else {
        stem.to_owned()
    }
}

/// Monta o aviso de conclusão/falha de um trabalho de arquivo.
pub(super) fn archive_notice(
    destination: &Path,
    result: Result<(), String>,
    compress: bool,
) -> Notice {
    match result {
        Ok(()) => {
            let name = destination
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| destination.display().to_string());
            let text = if compress {
                rust_i18n::t!("compress_done", name = name)
            } else {
                rust_i18n::t!("extract_done", name = name)
            };
            Notice::info(text.to_string())
        }
        Err(error) => {
            let text = if compress {
                rust_i18n::t!("compress_failed", error = error)
            } else {
                rust_i18n::t!("extract_failed", error = error)
            };
            Notice::error(text.to_string())
        }
    }
}

/// Corta um texto longo para exibição, sinalizando com `…`.
pub(super) fn truncate_for_display(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let mut output: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        output.push('…');
    }
    output
}

/// Interpreta `#rrggbb` (o `#` é opcional).
pub(super) fn parse_hex_color(raw: &str) -> Option<Color32> {
    let hex = raw.trim().trim_start_matches('#');
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let red = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let green = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let blue = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Color32::from_rgb(red, green, blue))
}
