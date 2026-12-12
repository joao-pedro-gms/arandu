//! Operações de filesystem puras e reutilizáveis.

use std::cmp::Reverse;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use thiserror::Error;

/// Entrada de diretório exibida na listagem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Nome do item (sem o caminho).
    pub name: String,
    /// Caminho completo do item.
    pub path: PathBuf,
    /// Se o item é um diretório.
    pub is_dir: bool,
    /// Tamanho em bytes (0 quando o sistema não informa).
    pub size: u64,
    /// Última modificação, ou [`UNIX_EPOCH`] quando indisponível.
    pub modified: SystemTime,
}

/// Erros ao listar diretórios.
#[derive(Debug, Error)]
pub enum CoreError {
    /// O caminho não existe.
    #[error("diretório não encontrado: {path}")]
    NotFound {
        /// Caminho informado.
        path: PathBuf,
    },

    /// O processo não tem permissão para ler o diretório.
    #[error("permissão negada ao acessar: {path}")]
    PermissionDenied {
        /// Caminho informado.
        path: PathBuf,
    },

    /// Outro erro de I/O ao abrir o diretório.
    #[error("erro de I/O ao listar {path}")]
    Io {
        /// Caminho informado.
        path: PathBuf,
        /// Erro original do sistema.
        #[source]
        source: std::io::Error,
    },

    /// Falha ao criar ou extrair um arquivo compactado (zip/tar).
    #[error("erro de compactação em {path}")]
    Archive {
        /// Caminho do arquivo compactado ou da origem afetada.
        path: PathBuf,
        /// Erro original do backend de compactação.
        #[source]
        source: crate::archive::ArchiveError,
    },
}

impl CoreError {
    pub(crate) fn from_io(path: &Path, source: std::io::Error) -> Self {
        match source.kind() {
            std::io::ErrorKind::NotFound => Self::NotFound {
                path: path.to_path_buf(),
            },
            std::io::ErrorKind::PermissionDenied => Self::PermissionDenied {
                path: path.to_path_buf(),
            },
            _ => Self::Io {
                path: path.to_path_buf(),
                source,
            },
        }
    }
}

/// Lista o conteúdo de um diretório.
///
/// Diretórios vêm primeiro, depois os arquivos, ambos em ordem alfabética
/// case-insensitive. Itens que não puderem ser lidos individualmente são
/// ignorados. Symlinks não são seguidos (`symlink_metadata`): um link para
/// diretório aparece como arquivo nesta etapa.
///
/// # Erros
///
/// Retorna [`CoreError`] quando o diretório em si não puder ser aberto
/// (inexistente, sem permissão, etc.).
pub fn list_dir(path: impl AsRef<Path>) -> Result<Vec<Entry>, CoreError> {
    let path = path.as_ref();
    let read_dir = fs::read_dir(path).map_err(|err| CoreError::from_io(path, err))?;

    let mut entries = Vec::new();
    for item in read_dir {
        let Ok(item) = item else {
            continue;
        };
        let item_path = item.path();
        // `symlink_metadata` não segue o link, evitando sair da árvore.
        let Ok(metadata) = fs::symlink_metadata(&item_path) else {
            continue;
        };
        // Nomes não-UTF-8 continuam visíveis (com U+FFFD); o `path`
        // permanece exato para abrir o item.
        let name = item.file_name().to_string_lossy().into_owned();

        entries.push(Entry {
            name,
            path: item_path,
            is_dir: metadata.is_dir(),
            size: metadata.len(),
            modified: metadata.modified().unwrap_or(UNIX_EPOCH),
        });
    }

    entries.sort_by_cached_key(|entry| {
        (
            Reverse(entry.is_dir),
            entry.name.to_lowercase(),
            entry.name.clone(),
        )
    });

    Ok(entries)
}

/// Formata um tamanho em bytes para uma representação legível.
///
/// Usa potências de 1024 (KiB, MiB, ...), com uma casa decimal abaixo de 10
/// unidades e sem casas decimais a partir disso.
///
/// # Exemplos
///
/// ```
/// use arandu_core::fs::format_size;
///
/// assert_eq!(format_size(0), "0 B");
/// assert_eq!(format_size(1024), "1.0 KiB");
/// assert_eq!(format_size(1536), "1.5 KiB");
/// assert_eq!(format_size(1024 * 1024 - 1), "1.0 MiB");
/// ```
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 7] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];

    if bytes < 1024 {
        return format!("{bytes} B");
    }

    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }

    // Promove a unidade quando o arredondamento atingir 1024
    // (ex.: 1023.999 KiB formataria "1024 KiB"; aqui vira "1.0 MiB").
    loop {
        let rounded = if value >= 10.0 {
            value.round()
        } else {
            (value * 10.0).round() / 10.0
        };
        if rounded >= 1024.0 && unit < UNITS.len() - 1 {
            value /= 1024.0;
            unit += 1;
        } else {
            break;
        }
    }

    if value >= 10.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::UNIX_EPOCH;

    use super::{CoreError, format_size, list_dir};
    use tempfile::TempDir;

    fn fixture() -> TempDir {
        let dir = tempfile::tempdir().expect("cria diretório temporário");
        fs::create_dir(dir.path().join("beta_dir")).expect("cria beta_dir");
        fs::create_dir(dir.path().join("Alpha_dir")).expect("cria Alpha_dir");
        fs::write(dir.path().join("zeta.txt"), b"z").expect("cria zeta.txt");
        fs::write(dir.path().join("Alpha.txt"), b"alpha").expect("cria Alpha.txt");
        dir
    }

    #[test]
    fn lists_directories_first_then_files_case_insensitively() {
        let dir = fixture();
        let entries = list_dir(dir.path()).expect("lista diretório");

        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, ["Alpha_dir", "beta_dir", "Alpha.txt", "zeta.txt"]);
        assert!(entries[0].is_dir);
        assert!(!entries[2].is_dir);
    }

    #[test]
    fn fills_entry_metadata() {
        let dir = fixture();
        let entries = list_dir(dir.path()).expect("lista diretório");

        let alpha = entries
            .iter()
            .find(|entry| entry.name == "Alpha.txt")
            .expect("encontra Alpha.txt");
        assert_eq!(alpha.path, dir.path().join("Alpha.txt"));
        assert_eq!(alpha.size, 5);
        assert!(alpha.modified >= UNIX_EPOCH);
    }

    #[test]
    fn empty_directory_yields_empty_vec() {
        let dir = tempfile::tempdir().expect("cria diretório temporário");
        let entries = list_dir(dir.path()).expect("lista diretório vazio");
        assert!(entries.is_empty());
    }

    #[test]
    fn missing_directory_returns_error() {
        let dir = tempfile::tempdir().expect("cria diretório temporário");
        let missing = dir.path().join("nao-existe");

        let err = list_dir(&missing).expect_err("deve falhar");
        assert!(matches!(err, CoreError::NotFound { .. }));
    }

    #[test]
    fn formats_small_sizes_in_bytes() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1023), "1023 B");
    }

    #[test]
    fn formats_binary_units() {
        assert_eq!(format_size(1024), "1.0 KiB");
        assert_eq!(format_size(1536), "1.5 KiB");
        assert_eq!(format_size(10 * 1024 * 1024), "10 MiB");
    }

    #[test]
    fn format_size_promotes_when_rounding_reaches_1024() {
        // 1 MiB - 1 arredonda para 1024 KiB; deve promover para MiB.
        assert_eq!(format_size(1024 * 1024 - 1), "1.0 MiB");
        assert_eq!(format_size(1023 * 1024), "1023 KiB");
    }

    #[test]
    fn format_size_covers_pib_and_eib() {
        assert_eq!(format_size(1024u64.pow(5)), "1.0 PiB");
        assert_eq!(format_size(1024u64.pow(6)), "1.0 EiB");
    }

    // Só Linux: o APFS (macOS) rejeita nomes não-UTF8 já na criação do arquivo.
    // O código de produção (lossy) é multiplataforma; o teste precisa de FS que os aceite.
    #[cfg(target_os = "linux")]
    #[test]
    fn lists_non_utf8_names_with_exact_path() {
        use std::os::unix::ffi::OsStringExt;
        let dir = tempfile::tempdir().expect("cria diretório");
        let raw = std::ffi::OsString::from_vec(b"inv\xfflido.txt".to_vec());
        let path = dir.path().join(&raw);
        fs::write(&path, b"x").expect("cria arquivo nome inválido");
        let entries = list_dir(dir.path()).expect("lista");
        let entry = entries
            .iter()
            .find(|e| e.path == path)
            .expect("entrada não-UTF-8 visível com path exato");
        assert!(
            entry.name.contains(char::REPLACEMENT_CHARACTER),
            "nome lossy: {}",
            entry.name
        );
    }
}
