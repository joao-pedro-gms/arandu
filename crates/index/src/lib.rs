//! Indexação e busca global do Arandu — núcleo da fase 2.
//!
//! O crate expõe três peças independentes:
//!
//! - [`Indexer`] percorre a árvore de diretórios em background (walkdir, sem
//!   seguir symlinks e ignorando entradas ocultas);
//! - [`FuzzyMatcher`] pontua matches por subsequência no estilo do fzf;
//! - [`IndexStore`] mantém o índice em memória e devolve os melhores
//!   resultados para uma consulta.
//!
//! A persistência em disco e o watcher de mudanças ficam para PRs seguintes.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use thiserror::Error;
use walkdir::WalkDir;

/// Limite padrão de entradas indexadas.
///
/// Um `$HOME` grande pode ter milhões de arquivos; o teto evita que o primeiro
/// scan consuma memória e CPU sem controle.
pub const DEFAULT_MAX_ENTRIES: usize = 200_000;

/// Intervalo de entradas entre callbacks de progresso do scan.
const PROGRESS_STEP: usize = 1_024;

/// Bônus aplicado quando a consulta casa com o nome do arquivo.
///
/// O caminho completo contém o nome no final, mas um match no nome é muito
/// mais relevante para quick-open do que um match em um diretório ancestral.
const NAME_BONUS: u32 = 1_000;

/// Erros do indexador.
#[derive(Debug, Error)]
pub enum IndexError {
    /// A raiz informada não existe.
    #[error("caminho raiz inválido: {path}")]
    InvalidRoot {
        /// Caminho informado.
        path: PathBuf,
    },

    /// A raiz existe, mas não é um diretório.
    #[error("caminho raiz não é um diretório: {path}")]
    NotDirectory {
        /// Caminho informado.
        path: PathBuf,
    },

    /// Falha de I/O ao inspecionar a raiz.
    #[error("falha ao inspecionar {path}")]
    Io {
        /// Caminho informado.
        path: PathBuf,
        /// Erro original do sistema.
        #[source]
        source: std::io::Error,
    },
}

/// Entrada do índice global.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEntry {
    /// Caminho completo.
    pub path: PathBuf,
    /// Nome do item (sem o caminho).
    pub name: String,
    /// Se o item é um diretório.
    pub is_dir: bool,
    /// Tamanho em bytes (0 quando indisponível).
    pub size: u64,
    /// Última modificação, ou [`UNIX_EPOCH`] quando indisponível.
    pub modified: SystemTime,
}

/// Indexador de disco com limite configurável.
#[derive(Debug, Clone)]
pub struct Indexer {
    max_entries: usize,
}

impl Default for Indexer {
    fn default() -> Self {
        Self::new()
    }
}

impl Indexer {
    /// Cria um indexador com o limite padrão.
    pub fn new() -> Self {
        Self {
            max_entries: DEFAULT_MAX_ENTRIES,
        }
    }

    /// Cria um indexador com um limite explícito de entradas.
    pub fn with_limit(max_entries: usize) -> Self {
        Self { max_entries }
    }

    /// Percorre `root` e devolve as entradas encontradas.
    ///
    /// Erros de permissão em subdiretórios são ignorados silenciosamente, como
    /// manda a UX do quick-open: um diretório ilegível não deve interromper o
    /// índice inteiro. `cancel` é consultado a cada entrada.
    pub fn scan(&self, root: &Path, cancel: &AtomicBool) -> Vec<IndexEntry> {
        self.scan_outcome(root, cancel, |_| {}).entries
    }

    /// Como [`Indexer::scan`], mas propaga erros da raiz.
    pub fn scan_result(
        &self,
        root: &Path,
        cancel: &AtomicBool,
    ) -> Result<Vec<IndexEntry>, IndexError> {
        let outcome = self.scan_outcome(root, cancel, |_| {});
        match outcome.root_error {
            Some(error) => Err(error),
            None => Ok(outcome.entries),
        }
    }

    /// Percorre `root` chamando `on_progress` a cada lote de entradas.
    ///
    /// O callback recebe o total acumulado e é útil para a UI mostrar
    /// "indexando…" com contagem enquanto o scan roda em background.
    /// Raiz inválida resulta em índice vazio, como em [`Indexer::scan`];
    /// prefira [`Indexer::scan_outcome`] quando o chamador precisa
    /// distinguir truncamento/cancelamento/erro de raiz.
    pub fn scan_with_progress(
        &self,
        root: &Path,
        cancel: &AtomicBool,
        on_progress: impl FnMut(usize),
    ) -> Vec<IndexEntry> {
        self.scan_outcome(root, cancel, on_progress).entries
    }

    /// Percorre `root` como [`Indexer::scan_with_progress`], devolvendo um
    /// [`ScanOutcome`] que distingue scan completo, truncamento pelo teto de
    /// entradas, cancelamento e erro de raiz. Erros de permissão em
    /// subdiretórios seguem silenciosos (não são erro de raiz).
    pub fn scan_outcome(
        &self,
        root: &Path,
        cancel: &AtomicBool,
        mut on_progress: impl FnMut(usize),
    ) -> ScanOutcome {
        let mut entries = Vec::new();
        on_progress(0);
        if let Err(error) = validate_root(root) {
            return ScanOutcome {
                entries,
                truncated: false,
                cancelled: false,
                root_error: Some(error),
            };
        }

        let walker = WalkDir::new(root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| entry.depth() == 0 || !is_hidden(entry.file_name()));

        let mut truncated = false;
        let mut cancelled = false;
        for item in walker {
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }
            if entries.len() >= self.max_entries {
                truncated = true;
                break;
            }
            let Ok(item) = item else {
                // Erros de permissão/IO em subárvores são silenciosos.
                continue;
            };
            if item.depth() == 0 {
                continue;
            }

            let path = item.path();
            // Nomes não-UTF8 são mantidos via lossy (o path permanece exato).
            let name = item.file_name().to_string_lossy().into_owned();

            // Com `follow_links(false)`, `DirEntry::metadata` equivale a
            // `symlink_metadata` (verificado no fonte do walkdir), sem
            // seguir links para fora da árvore.
            let Ok(metadata) = item.metadata() else {
                continue;
            };

            entries.push(IndexEntry {
                path: path.to_path_buf(),
                name,
                is_dir: item.file_type().is_dir(),
                size: metadata.len(),
                modified: metadata.modified().unwrap_or(UNIX_EPOCH),
            });

            if entries.len() % PROGRESS_STEP == 0 {
                on_progress(entries.len());
            }
        }

        on_progress(entries.len());
        ScanOutcome {
            entries,
            truncated,
            cancelled,
            root_error: None,
        }
    }
}

/// Valida a raiz do scan (existe e é diretório).
fn validate_root(root: &Path) -> Result<(), IndexError> {
    let metadata = fs::metadata(root).map_err(|source| {
        if source.kind() == std::io::ErrorKind::NotFound {
            IndexError::InvalidRoot {
                path: root.to_path_buf(),
            }
        } else {
            IndexError::Io {
                path: root.to_path_buf(),
                source,
            }
        }
    })?;
    if !metadata.is_dir() {
        return Err(IndexError::NotDirectory {
            path: root.to_path_buf(),
        });
    }
    Ok(())
}

/// Resultado completo de um scan: distingue fim natural, truncamento pelo
/// teto de entradas, cancelamento pelo chamador e erro de raiz — casos que
/// as assinaturas `Vec`-only ([`Indexer::scan`]) não conseguem expressar.
#[derive(Debug)]
pub struct ScanOutcome {
    /// Entradas coletadas (parcial quando truncado/cancelado, vazia quando
    /// `root_error` está presente).
    pub entries: Vec<IndexEntry>,
    /// `true` quando o scan parou por atingir `max_entries` havendo
    /// potencialmente mais entradas não visitadas.
    pub truncated: bool,
    /// `true` quando o scan parou porque o flag de cancelamento foi setado.
    pub cancelled: bool,
    /// Erro de raiz (inexistente/não-diretório/I/O), quando houve.
    pub root_error: Option<IndexError>,
}

/// Nome oculto no estilo Unix (começa com `.`).
fn is_hidden(name: &std::ffi::OsStr) -> bool {
    name.to_string_lossy().starts_with('.')
}

/// Matcher fuzzy determinístico, sem cache.
#[derive(Debug, Clone)]
pub struct FuzzyMatcher {
    name_bonus: u32,
}

impl Default for FuzzyMatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl FuzzyMatcher {
    /// Matcher com o bônus de nome padrão.
    pub fn new() -> Self {
        Self {
            name_bonus: NAME_BONUS,
        }
    }

    /// Matcher com bônus de nome customizado (útil em testes).
    pub fn with_name_bonus(name_bonus: u32) -> Self {
        Self { name_bonus }
    }

    /// Pontua `query` contra a entrada, ou `None` se não houver subsequência.
    ///
    /// A consulta é case-insensitive. O match no nome do arquivo ganha um
    /// bônus fixo sobre o match no caminho completo; dentro de um texto, ganha
    /// mais pontos quem tem caracteres consecutivos e início de palavra
    /// (início do texto ou após `/`, `-`, `_` e `.`).
    pub fn matches(&self, query: &str, entry: &IndexEntry) -> Option<u32> {
        if query.is_empty() {
            return Some(0);
        }
        let lowered: Vec<char> = query.to_lowercase().chars().collect();
        self.matches_lowered(&lowered, entry)
    }

    fn matches_lowered(&self, query: &[char], entry: &IndexEntry) -> Option<u32> {
        if query.is_empty() {
            return Some(0);
        }
        let name = score_text(query, &entry.name);
        let path = score_text(query, &entry.path.to_string_lossy());
        match (name, path) {
            (Some(name_score), _) => Some(name_score.saturating_add(self.name_bonus)),
            (None, Some(path_score)) => Some(path_score),
            (None, None) => None,
        }
    }
}

/// Início de palavra: começo do texto, após separador, ou fronteira
/// camelCase (anterior minúscula/dígito e atual maiúscula, no texto original).
fn at_word_start(orig: &[char], index: usize) -> bool {
    if index == 0 {
        return true;
    }
    let previous = orig[index - 1];
    if matches!(previous, '/' | '\\' | '-' | '_' | '.' | ' ' | '\t') {
        return true;
    }
    (previous.is_lowercase() || previous.is_ascii_digit()) && orig[index].is_uppercase()
}

fn greedy_score(query: &[char], lowered: &[char], orig: &[char], forward: bool) -> Option<u32> {
    let mut score = 0u32;
    let mut previous_match: Option<usize> = None;
    let mut matched = 0usize;
    let indices: Vec<usize> = if forward {
        (0..lowered.len()).collect()
    } else {
        (0..lowered.len()).rev().collect()
    };
    for index in indices {
        if matched >= query.len() {
            break;
        }
        let query_char = if forward {
            query[matched]
        } else {
            query[query.len() - 1 - matched]
        };
        if lowered[index] != query_char {
            continue;
        }
        score = score.saturating_add(16);
        let consecutive = match previous_match {
            Some(previous) if forward => previous + 1 == index,
            Some(previous) => index + 1 == previous,
            None => false,
        };
        if consecutive {
            score = score.saturating_add(20);
        }
        if at_word_start(orig, index) {
            score = score.saturating_add(12);
        }
        previous_match = Some(index);
        matched += 1;
    }
    (matched == query.len()).then_some(score)
}

/// Pontua uma subsequência `query` (já em minúsculas) dentro de `text`.
/// Tenta alinhamentos greedy para frente e para trás e fica com o melhor.
fn score_text(query: &[char], text: &str) -> Option<u32> {
    if query.is_empty() {
        return Some(0);
    }
    let orig: Vec<char> = text.chars().collect();
    let lowered: Vec<char> = text.to_lowercase().chars().collect();
    // `to_lowercase` pode expandir caracteres; só usa camelCase quando os
    // índices alinham 1:1, caso contrário o `orig` é espelhado no lowered.
    let orig_aligned: Vec<char> = if orig.len() == lowered.len() {
        orig
    } else {
        lowered.clone()
    };
    let forward = greedy_score(query, &lowered, &orig_aligned, true);
    let backward = greedy_score(query, &lowered, &orig_aligned, false);
    match (forward, backward) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// Índice em memória compartilhável entre a UI e threads de background.
///
/// O conteúdo vive num `Arc<Vec<_>>` trocado sob mutex: `update` só troca o
/// ponteiro (custo constante, sem clonar entradas) e `search` clona o `Arc`,
/// solta o lock e pontua sobre o snapshot — escritores nunca esperam um
/// scoring terminar, e cada busca vê uma geração consistente do índice.
#[derive(Clone, Default)]
pub struct IndexStore {
    entries: Arc<Mutex<Arc<Vec<IndexEntry>>>>,
}

impl std::fmt::Debug for IndexStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("IndexStore")
            .field("len", &self.len())
            .finish()
    }
}

impl IndexStore {
    /// Cria um índice vazio.
    pub fn new() -> Self {
        Self::default()
    }

    /// Substitui todo o conteúdo do índice.
    pub fn update(&self, entries: Vec<IndexEntry>) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Arc::new(entries);
    }

    /// Snapshot consistente do conteúdo atual (custo constante).
    fn snapshot(&self) -> Arc<Vec<IndexEntry>> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(&guard)
    }

    /// Quantidade de entradas indexadas.
    pub fn len(&self) -> usize {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.len()
    }

    /// Se o índice está vazio.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Devolve os `limit` melhores resultados para `query`.
    ///
    /// O resultado é ordenado por score decrescente; empates são desempatados
    /// pelo caminho para manter a lista determinística. As entradas são
    /// clonadas porque o índice pode ser atualizado por outra thread.
    pub fn search(&self, query: &str, limit: usize) -> Vec<(u32, IndexEntry)> {
        if limit == 0 {
            return Vec::new();
        }

        let matcher = FuzzyMatcher::new();
        // Query em minúsculas UMA vez por busca (não por entrada/texto).
        let lowered: Vec<char> = query.to_lowercase().chars().collect();
        // Snapshot: o lock é solto antes do scoring (que é o trabalho caro);
        // um update concorrente não espera a busca terminar.
        let snapshot = self.snapshot();

        let mut scored: Vec<(u32, &IndexEntry)> = snapshot
            .iter()
            .filter_map(|entry| {
                matcher
                    .matches_lowered(&lowered, entry)
                    .map(|score| (score, entry))
            })
            .collect();

        let ordering = |(score_a, entry_a): &(u32, &IndexEntry),
                        (score_b, entry_b): &(u32, &IndexEntry)| {
            score_b
                .cmp(score_a)
                .then_with(|| entry_a.path.cmp(&entry_b.path))
        };
        if scored.len() > limit {
            // Top-k: particiona os `limit` melhores sem ordenar tudo.
            scored.select_nth_unstable_by(limit - 1, ordering);
            scored.truncate(limit);
        }
        scored.sort_by(ordering);
        scored
            .into_iter()
            .map(|(score, entry)| (score, entry.clone()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::time::{Duration, UNIX_EPOCH};

    fn entry(name: &str, path: &str) -> IndexEntry {
        IndexEntry {
            path: PathBuf::from(path),
            name: name.to_owned(),
            is_dir: false,
            size: 0,
            modified: UNIX_EPOCH + Duration::from_secs(1),
        }
    }

    fn scan_all(dir: &Path) -> Vec<IndexEntry> {
        Indexer::new().scan(dir, &AtomicBool::new(false))
    }

    #[test]
    fn scan_finds_files_and_directories() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("arquivo.txt"), b"x").expect("arquivo");
        fs::create_dir(dir.path().join("pasta")).expect("pasta");
        fs::write(dir.path().join("pasta").join("neto.md"), b"y").expect("neto");

        let entries = scan_all(dir.path());
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();

        assert!(names.contains(&"arquivo.txt"));
        assert!(names.contains(&"pasta"));
        assert!(names.contains(&"neto.md"));
        assert!(
            entries
                .iter()
                .any(|entry| entry.name == "pasta" && entry.is_dir)
        );
    }

    #[test]
    fn scan_skips_hidden_files_and_directories() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("visivel.txt"), b"x").expect("visivel");
        fs::write(dir.path().join(".oculto.txt"), b"x").expect("oculto");
        fs::create_dir(dir.path().join(".git")).expect("dir oculto");
        fs::write(dir.path().join(".git").join("config"), b"x").expect("config");

        let names: Vec<String> = scan_all(dir.path())
            .into_iter()
            .map(|entry| entry.name)
            .collect();

        assert_eq!(names, vec!["visivel.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn scan_does_not_follow_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("tempdir externo");
        fs::write(outside.path().join("externo.txt"), b"x").expect("externo");
        symlink(outside.path(), dir.path().join("link")).expect("symlink");

        let entries = scan_all(dir.path());
        assert!(
            entries
                .iter()
                .any(|entry| entry.name == "link" && !entry.is_dir)
        );
        assert!(!entries.iter().any(|entry| entry.name == "externo.txt"));
    }

    #[test]
    fn scan_respects_entry_limit() {
        let dir = tempfile::tempdir().expect("tempdir");
        for index in 0..10 {
            fs::write(dir.path().join(format!("arquivo-{index}.txt")), b"x").expect("arquivo");
        }

        let entries = Indexer::with_limit(3).scan(dir.path(), &AtomicBool::new(false));
        assert_eq!(entries.len(), 3);
    }

    #[test]
    fn scan_stops_when_cancelled() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("arquivo.txt"), b"x").expect("arquivo");
        let cancel = AtomicBool::new(true);

        assert!(Indexer::new().scan(dir.path(), &cancel).is_empty());
    }

    #[test]
    fn scan_invalid_root_returns_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("nao-existe");
        let cancel = AtomicBool::new(false);

        assert!(matches!(
            Indexer::new().scan_result(&missing, &cancel),
            Err(IndexError::InvalidRoot { .. })
        ));
        assert!(Indexer::new().scan(&missing, &cancel).is_empty());
    }

    #[test]
    fn consecutive_matches_score_higher_than_dispersed() {
        let matcher = FuzzyMatcher::new();
        let consecutive = entry("abc.txt", "/tmp/abc.txt");
        let dispersed = entry("a-b-c.txt", "/tmp/a-b-c.txt");

        let consecutive_score = matcher.matches("abc", &consecutive).expect("match");
        let dispersed_score = matcher.matches("abc", &dispersed).expect("match");

        assert!(consecutive_score > dispersed_score);
    }

    #[test]
    fn fuzzy_match_is_case_insensitive() {
        let matcher = FuzzyMatcher::new();
        let candidate = entry("README.md", "/tmp/README.md");

        assert!(matcher.matches("readme", &candidate).is_some());
        assert!(matcher.matches("ReAdMe", &candidate).is_some());
    }

    #[test]
    fn fuzzy_match_requires_subsequence() {
        let matcher = FuzzyMatcher::new();
        let candidate = entry("arquivo.txt", "/tmp/arquivo.txt");

        assert!(matcher.matches("arq", &candidate).is_some());
        assert!(matcher.matches("aqr", &candidate).is_none());
    }

    #[test]
    fn name_match_outweighs_path_match() {
        let matcher = FuzzyMatcher::new();
        let by_name = entry("relatorio.txt", "/tmp/diversos/relatorio.txt");
        let by_path = entry("x.txt", "/tmp/relatorio/x.txt");

        let name_score = matcher.matches("relatorio", &by_name).expect("nome");
        let path_score = matcher.matches("relatorio", &by_path).expect("caminho");

        assert!(name_score > path_score);
    }

    #[test]
    fn search_returns_top_results_ordered_and_limited() {
        let store = IndexStore::new();
        store.update(vec![
            entry("a-b-c.txt", "/tmp/a-b-c.txt"),
            entry("abc.txt", "/tmp/abc.txt"),
            entry("outro.txt", "/tmp/outro.txt"),
        ]);

        let results = store.search("abc", 2);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].1.name, "abc.txt");
        assert!(results[0].0 >= results[1].0);

        assert!(store.search("abc", 0).is_empty());
    }

    #[test]
    fn update_replaces_previous_entries() {
        let store = IndexStore::new();
        store.update(vec![
            entry("antigo.txt", "/tmp/antigo.txt"),
            entry("velho.txt", "/tmp/velho.txt"),
        ]);
        assert_eq!(store.len(), 2);

        store.update(vec![entry("novo.txt", "/tmp/novo.txt")]);
        assert_eq!(store.len(), 1);
        assert!(store.search("antigo", 10).is_empty());
        assert_eq!(store.search("novo", 10)[0].1.name, "novo.txt");
    }

    #[test]
    fn backward_greedy_prefers_late_consecutive_match() {
        // Forward puro: a(0)=28, b(1)=36, c(5)=16 -> 80.
        // Backward: c(5)=16, b(4)=36, a(3)=36 -> 88 (melhor).
        let score = score_text(&['a', 'b', 'c'], "abXabc").expect("match");
        assert_eq!(score, 88);
    }

    #[test]
    fn camelcase_boundary_scores_like_word_start() {
        let camel = score_text(&['f', 'b'], "fooBar").expect("camel");
        let plain = score_text(&['f', 'b'], "foobar").expect("plain");
        assert!(camel > plain, "camel={camel} plain={plain}");
        // 'b' em fooBar: 16 + 12 (camel) = 28; 'f': 16+12; total 56.
        assert_eq!(camel, 56);
    }

    #[test]
    fn scan_with_progress_invalid_root_is_empty() {
        let cancel = AtomicBool::new(false);
        let entries =
            Indexer::new().scan_with_progress(Path::new("/nao/existe/arandu"), &cancel, |_| {});
        assert!(entries.is_empty());
    }

    // Só Linux: o APFS (macOS) rejeita nomes não-UTF8 já na criação do arquivo.
    #[cfg(target_os = "linux")]
    #[test]
    fn scan_keeps_non_utf8_names_lossy() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let raw = std::ffi::OsStr::from_bytes(b"arquivo-\xff.txt");
        fs::write(dir.path().join(raw), b"x").expect("arquivo");
        let entries = scan_all(dir.path());
        assert_eq!(entries.len(), 1);
        // Path permanece exato; name é lossy.
        assert_eq!(entries[0].path, dir.path().join(raw));
        assert!(entries[0].name.contains('\u{fffd}'));
    }

    #[test]
    fn search_top_k_keeps_best_with_limit() {
        let store = IndexStore::new();
        let mut entries: Vec<_> = (0..50)
            .map(|i| entry(&format!("a-b-c-{i}.txt"), &format!("/tmp/a-b-c-{i}.txt")))
            .collect();
        entries.push(entry("abc.txt", "/tmp/abc.txt"));
        store.update(entries);
        let results = store.search("abc", 3);
        assert_eq!(results.len(), 3);
        assert_eq!(results[0].1.name, "abc.txt");
    }

    #[test]
    fn empty_query_returns_entries() {
        let store = IndexStore::new();
        store.update(vec![entry("a.txt", "/tmp/a.txt")]);

        let results = store.search("", 5);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, 0);
    }

    #[test]
    fn scan_outcome_reports_truncation() {
        let dir = tempfile::tempdir().expect("tempdir");
        for index in 0..10 {
            fs::write(dir.path().join(format!("arquivo-{index}.txt")), b"x").expect("arquivo");
        }

        let outcome =
            Indexer::with_limit(3).scan_outcome(dir.path(), &AtomicBool::new(false), |_| {});

        assert!(outcome.truncated, "teto atingido deve marcar truncated");
        assert!(!outcome.cancelled);
        assert!(outcome.root_error.is_none());
        assert_eq!(outcome.entries.len(), 3);
    }

    #[test]
    fn scan_outcome_reports_cancellation_and_complete() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("arquivo.txt"), b"x").expect("arquivo");

        let cancelled = Indexer::new().scan_outcome(dir.path(), &AtomicBool::new(true), |_| {});
        assert!(cancelled.cancelled);
        assert!(!cancelled.truncated);
        assert!(cancelled.entries.is_empty());

        let complete = Indexer::new().scan_outcome(dir.path(), &AtomicBool::new(false), |_| {});
        assert!(!complete.cancelled);
        assert!(!complete.truncated);
        assert!(complete.root_error.is_none());
        assert_eq!(complete.entries.len(), 1);
    }

    #[test]
    fn scan_outcome_reports_root_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("nao-existe");

        let outcome = Indexer::new().scan_outcome(&missing, &AtomicBool::new(false), |_| {});

        assert!(matches!(
            outcome.root_error,
            Some(IndexError::InvalidRoot { .. })
        ));
        assert!(outcome.entries.is_empty());
        assert!(!outcome.truncated && !outcome.cancelled);
    }

    #[test]
    fn search_uses_consistent_snapshot_under_concurrent_updates() {
        // Gerações alternam conjuntos disjuntos; uma busca nunca deve misturar
        // entradas de duas gerações (snapshot Arc) nem travar/panicar.
        let store = IndexStore::new();
        let generation = |prefix: &str| -> Vec<IndexEntry> {
            (0..20)
                .map(|i| {
                    entry(
                        &format!("{prefix}-{i}.txt"),
                        &format!("/tmp/{prefix}-{i}.txt"),
                    )
                })
                .collect()
        };
        store.update(generation("alpha"));

        let writer = {
            let store = store.clone();
            std::thread::spawn(move || {
                for round in 0..200 {
                    store.update(generation(if round % 2 == 0 { "beta" } else { "alpha" }));
                }
            })
        };

        for _ in 0..200 {
            let results = store.search("alpha", 50);
            assert!(
                results.iter().all(|(_, e)| e.name.starts_with("alpha")),
                "snapshot misturou gerações: {:?}",
                results.iter().map(|(_, e)| &e.name).collect::<Vec<_>>()
            );
        }
        writer.join().expect("thread escritora termina");
    }
}
