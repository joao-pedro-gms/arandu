//! Criação e extração de arquivos compactados (zip e tar).
//!
//! O suporte cobre os formatos com implementação madura e puramente Rust:
//! zip (via `zip` com deflate) e tar (via `tar`). A extração aceita também
//! `.tar.gz`/`.tgz`, descomprimindo via `flate2::read::GzDecoder` (Rust puro,
//! sem zlib C); a criação (`create_tar`) continua gerando tar sem compressão.
//! **7z fica fora do escopo**:
//! não há crate mantida e puramente Rust para o formato; adicionar uma
//! dependência C/FFI quebraria a política de build portátil do projeto.
//!
//! Os entry names são relativos ao diretório pai comum dos `sources`: cada
//! origem contribui com o próprio nome (arquivo) ou com o próprio nome como
//! prefixo da árvore (diretório).
//!
//! # Segurança (zip-slip)
//!
//! Na extração, toda entrada com caminho absoluto ou contendo `..` é rejeitada
//! com erro — nada é escrito fora de `destination`.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use thiserror::Error;

use crate::fs::CoreError;

/// Formatos de arquivo compactado reconhecidos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFormat {
    /// Zip com compressão deflate.
    Zip,
    /// Tar (criação sem compressão; extração aceita `.tar`, `.tar.gz`, `.tgz`).
    Tar,
}

/// Erros internos da camada de compactação.
#[derive(Debug, Error)]
pub enum ArchiveError {
    /// Erro devolvido pela crate `zip`.
    #[error("erro de zip: {0}")]
    Zip(#[from] zip::result::ZipError),

    /// Erro de I/O do sistema ou da crate `tar`.
    #[error("erro de I/O: {0}")]
    Io(#[from] io::Error),

    /// Entrada com caminho inseguro (`..`, absoluto) ou nome inválido.
    #[error("entrada insegura: {entry}")]
    UnsafeEntry {
        /// Nome da entrada rejeitada.
        entry: String,
    },

    /// Entrada ou total excedem os [`ExtractLimits`] configurados.
    #[error("limite de extração excedido: {entry}")]
    LimitExceeded {
        /// Nome da entrada rejeitada (ou do arquivo, no total).
        entry: String,
    },

    /// O destino do arquivo está dentro de uma das origens.
    #[error("destino dentro da origem: {destination}")]
    DestinationInsideSource {
        /// Destino informado.
        destination: String,
    },

    /// Origem não é arquivo regular nem diretório (FIFO/socket/device).
    #[error("origem não é arquivo regular: {entry}")]
    NonRegularFile {
        /// Nome/caminho da origem rejeitada.
        entry: String,
    },

    /// Formato não reconhecido pela extensão.
    #[error("formato de arquivo não suportado: {path}")]
    UnsupportedFormat {
        /// Caminho informado.
        path: String,
    },
}

/// Limites de segurança da extração (anti zip-bomb).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtractLimits {
    /// Máximo de entradas no arquivo.
    pub max_entries: usize,
    /// Máximo de bytes descomprimidos por entrada.
    pub max_entry_bytes: u64,
    /// Máximo de bytes descomprimidos somando todas as entradas.
    pub max_total_bytes: u64,
}

impl ExtractLimits {
    /// Máximo de entradas aceito por padrão.
    pub const MAX_ENTRIES: usize = 100_000;
    /// Máximo de bytes por entrada por padrão (512 MiB).
    pub const MAX_ENTRY_BYTES: u64 = 512 * 1024 * 1024;
    /// Máximo total descomprimido por padrão (2 GiB).
    pub const MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
}

impl Default for ExtractLimits {
    fn default() -> Self {
        Self {
            max_entries: Self::MAX_ENTRIES,
            max_entry_bytes: Self::MAX_ENTRY_BYTES,
            max_total_bytes: Self::MAX_TOTAL_BYTES,
        }
    }
}

/// Detecta o formato de um arquivo pela extensão.
///
/// `.zip` → [`ArchiveFormat::Zip`]; `.tar`, `.tar.gz` e `.tgz` →
/// [`ArchiveFormat::Tar`] (a extração descomprime gzip quando a extensão
/// indica `.tar.gz`/`.tgz`). Qualquer outra extensão devolve `None`.
pub fn detect_format(path: &Path) -> Option<ArchiveFormat> {
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    if name.ends_with(".zip") {
        Some(ArchiveFormat::Zip)
    } else if name.ends_with(".tar") || name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        Some(ArchiveFormat::Tar)
    } else {
        None
    }
}

/// `true` quando a extensão do arquivo indica stream gzip (`.tar.gz`/`.tgz`).
fn is_gzipped_tar(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let name = name.to_ascii_lowercase();
    name.ends_with(".tar.gz") || name.ends_with(".tgz")
}

/// Cria um zip com `sources` em `destination`, comprimindo com deflate.
///
/// Cada origem entra com o próprio nome; diretórios são percorridos
/// recursivamente e o prefixo acompanha a árvore.
pub fn create_zip(sources: &[PathBuf], destination: &Path) -> Result<(), CoreError> {
    validate_destination_outside_sources(sources, destination)?;
    let file = File::create(destination).map_err(|err| CoreError::from_io(destination, err))?;
    let mut writer = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    for source in sources {
        let name = entry_root(source)?;
        add_to_zip(&mut writer, source, &name, options)
            .map_err(|error| archive_error(source, error))?;
    }

    writer
        .finish()
        .map_err(|source| archive_error(destination, ArchiveError::Zip(source)))?;
    Ok(())
}

/// Cria um tar (sem compressão) com `sources` em `destination`.
pub fn create_tar(sources: &[PathBuf], destination: &Path) -> Result<(), CoreError> {
    validate_destination_outside_sources(sources, destination)?;
    let file = File::create(destination).map_err(|err| CoreError::from_io(destination, err))?;
    let mut builder = tar::Builder::new(file);

    for source in sources {
        let name = entry_root(source)?;
        let metadata =
            fs::symlink_metadata(source).map_err(|err| CoreError::from_io(source, err))?;
        let result = if metadata.is_dir() {
            builder.append_dir_all(&name, source)
        } else {
            builder.append_path_with_name(source, &name)
        };
        result.map_err(|error| archive_error(source, ArchiveError::Io(error)))?;
    }

    builder
        .finish()
        .map_err(|error| archive_error(destination, ArchiveError::Io(error)))?;
    Ok(())
}

/// Extrai `archive` para `destination`, detectando o formato pela extensão.
///
/// `destination` é criado se não existir. Entradas com caminho absoluto ou
/// contendo `..` são rejeitadas (proteção contra zip-slip).
pub fn extract(archive: &Path, destination: &Path) -> Result<(), CoreError> {
    extract_with_limits(archive, destination, &ExtractLimits::default())
}

/// Variante de [`extract`] com [`ExtractLimits`] explícitos.
pub fn extract_with_limits(
    archive: &Path,
    destination: &Path,
    limits: &ExtractLimits,
) -> Result<(), CoreError> {
    let format = detect_format(archive).ok_or_else(|| {
        archive_error(
            archive,
            ArchiveError::UnsupportedFormat {
                path: archive.display().to_string(),
            },
        )
    })?;

    fs::create_dir_all(destination).map_err(|err| CoreError::from_io(destination, err))?;

    match format {
        ArchiveFormat::Zip => extract_zip(archive, destination, limits),
        ArchiveFormat::Tar => extract_tar(archive, destination, limits),
    }
}

fn extract_zip(
    archive: &Path,
    destination: &Path,
    limits: &ExtractLimits,
) -> Result<(), CoreError> {
    let file = File::open(archive).map_err(|err| CoreError::from_io(archive, err))?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|source| archive_error(archive, ArchiveError::Zip(source)))?;

    if zip.len() > limits.max_entries {
        return Err(archive_error(
            archive,
            ArchiveError::LimitExceeded {
                entry: archive.display().to_string(),
            },
        ));
    }

    let mut total_written = 0_u64;
    for index in 0..zip.len() {
        let mut entry = zip
            .by_index(index)
            .map_err(|source| archive_error(archive, ArchiveError::Zip(source)))?;

        let name = entry
            .name()
            .map_err(|source| archive_error(archive, ArchiveError::Zip(source)))?
            .into_owned();
        let relative = entry.enclosed_name().filter(|_| is_safe_name(&name));
        let Some(relative) = relative else {
            return Err(archive_error(
                archive,
                ArchiveError::UnsafeEntry { entry: name },
            ));
        };

        if entry.size() > limits.max_entry_bytes
            || total_written.saturating_add(entry.size()) > limits.max_total_bytes
        {
            return Err(archive_error(
                archive,
                ArchiveError::LimitExceeded { entry: name },
            ));
        }

        let target = destination.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(&target).map_err(|err| CoreError::from_io(&target, err))?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|err| CoreError::from_io(parent, err))?;
            }
            let mut output =
                File::create(&target).map_err(|err| CoreError::from_io(&target, err))?;
            // Cópia limitada mesmo se `entry.size()` mentir: lê no máximo o
            // restante permitido por entrada/total + 1 para detectar estouro.
            let allowed = limits
                .max_entry_bytes
                .min(limits.max_total_bytes.saturating_sub(total_written));
            let written = io::copy(
                &mut entry.by_ref().take(allowed.saturating_add(1)),
                &mut output,
            )
            .map_err(|err| CoreError::from_io(&target, err))?;
            if written > allowed {
                drop(output);
                let _ = fs::remove_file(&target);
                return Err(archive_error(
                    archive,
                    ArchiveError::LimitExceeded { entry: name },
                ));
            }
            total_written = total_written.saturating_add(written);
        }
    }

    Ok(())
}

fn extract_tar(
    archive: &Path,
    destination: &Path,
    limits: &ExtractLimits,
) -> Result<(), CoreError> {
    let file = File::open(archive).map_err(|err| CoreError::from_io(archive, err))?;
    // `.tar.gz`/`.tgz` são gzip sobre tar: desembrulhar o GzDecoder antes.
    let reader: Box<dyn Read> = if is_gzipped_tar(archive) {
        Box::new(flate2::read::GzDecoder::new(file))
    } else {
        Box::new(file)
    };
    let mut tar = tar::Archive::new(reader);
    let entries = tar
        .entries()
        .map_err(|err| archive_error(archive, ArchiveError::Io(err)))?;

    let mut count = 0_usize;
    let mut total = 0_u64;
    for entry in entries {
        count += 1;
        if count > limits.max_entries {
            return Err(archive_error(
                archive,
                ArchiveError::LimitExceeded {
                    entry: archive.display().to_string(),
                },
            ));
        }
        let mut entry = entry.map_err(|err| archive_error(archive, ArchiveError::Io(err)))?;
        let name = entry
            .path()
            .map_err(|err| archive_error(archive, ArchiveError::Io(err)))?
            .to_string_lossy()
            .into_owned();

        let entry_size = entry.header().size().unwrap_or(0);
        if entry_size > limits.max_entry_bytes
            || total.saturating_add(entry_size) > limits.max_total_bytes
        {
            return Err(archive_error(
                archive,
                ArchiveError::LimitExceeded {
                    entry: name.clone(),
                },
            ));
        }
        total = total.saturating_add(entry_size);

        // `unpack_in` já sanitiza, mas validamos o nome e o retorno para
        // tratar qualquer entrada fora de `destination` como erro explícito.
        if !is_safe_name(&name) {
            return Err(archive_error(
                archive,
                ArchiveError::UnsafeEntry { entry: name },
            ));
        }
        let unpacked = entry
            .unpack_in(destination)
            .map_err(|err| archive_error(archive, ArchiveError::Io(err)))?;
        if !unpacked {
            return Err(archive_error(
                archive,
                ArchiveError::UnsafeEntry { entry: name },
            ));
        }
    }

    Ok(())
}

/// `true` quando o nome da entrada pode ser juntado com segurança a
/// `destination` (não é absoluto nem contém `..`).
fn is_safe_name(name: &str) -> bool {
    let path = Path::new(name);
    !path.is_absolute()
        && !path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
}

/// Nome da origem dentro do arquivo (o próprio `file_name`).
fn entry_root(source: &Path) -> Result<String, CoreError> {
    source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| {
            archive_error(
                source,
                ArchiveError::UnsafeEntry {
                    entry: source.display().to_string(),
                },
            )
        })
}

fn add_to_zip<W: io::Write + io::Seek>(
    writer: &mut zip::ZipWriter<W>,
    source: &Path,
    entry: &str,
    options: zip::write::SimpleFileOptions,
) -> Result<(), ArchiveError> {
    // Iterativo com pilha explícita (sem recursão); filhos empilhados em
    // ordem reversa para serem processados na ordem alfabética original.
    let mut stack: Vec<(PathBuf, String)> = vec![(source.to_path_buf(), entry.to_owned())];
    while let Some((current, entry)) = stack.pop() {
        let metadata = fs::symlink_metadata(&current)?;
        // Segue symlink apenas para classificar (comportamento anterior);
        // FIFO/socket/device não são arquivo regular e são rejeitados
        // em vez de bloquear em `File::open`.
        let effective = if metadata.file_type().is_symlink() {
            fs::metadata(&current)?
        } else {
            metadata
        };
        if effective.is_dir() {
            writer.add_directory(format!("{entry}/"), options)?;
            let mut children: Vec<PathBuf> = fs::read_dir(&current)?
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .map(|child| child.path())
                .collect();
            children.sort();
            for child in children.into_iter().rev() {
                let name = child
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                stack.push((child, format!("{entry}/{name}")));
            }
        } else if effective.is_file() {
            let mut file = File::open(&current)?;
            writer.start_file(&entry, options)?;
            io::copy(&mut file, writer)?;
        } else {
            return Err(ArchiveError::NonRegularFile {
                entry: current.display().to_string(),
            });
        }
    }
    Ok(())
}

/// Rejeita `destination` canonicamente dentro de (ou igual a) qualquer
/// origem: criar o arquivo antes de percorrer as origens a incluiria na
/// própria árvore.
fn validate_destination_outside_sources(
    sources: &[PathBuf],
    destination: &Path,
) -> Result<(), CoreError> {
    let dest_canonical = canonicalize_destination(destination)?;
    for source in sources {
        let Ok(source_canonical) = source.canonicalize() else {
            continue; // origem inexistente: o erro aparece ao processá-la
        };
        let inside = dest_canonical == source_canonical
            || (source_canonical.is_dir() && dest_canonical.starts_with(&source_canonical));
        if inside {
            return Err(archive_error(
                destination,
                ArchiveError::DestinationInsideSource {
                    destination: destination.display().to_string(),
                },
            ));
        }
    }
    Ok(())
}

fn canonicalize_destination(destination: &Path) -> Result<PathBuf, CoreError> {
    if let Ok(canonical) = destination.canonicalize() {
        return Ok(canonical);
    }
    let file_name = destination.file_name().ok_or_else(|| {
        archive_error(
            destination,
            ArchiveError::UnsafeEntry {
                entry: destination.display().to_string(),
            },
        )
    })?;
    let parent = destination.parent().unwrap_or(Path::new("."));
    let parent_canonical = parent
        .canonicalize()
        .unwrap_or_else(|_| parent.to_path_buf());
    Ok(parent_canonical.join(file_name))
}

/// Normaliza o caminho para o reporte de erro.
fn archive_error(path: &Path, source: ArchiveError) -> CoreError {
    CoreError::Archive {
        path: path.to_path_buf(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;
    use std::path::Path;

    use super::{
        ArchiveFormat, ExtractLimits, create_tar, create_zip, detect_format, extract,
        extract_with_limits,
    };
    use tempfile::TempDir;

    fn tree() -> (TempDir, TempDir) {
        let work = tempfile::tempdir().expect("cria diretório temporário");
        let origin = work.path().join("origem");
        fs::create_dir_all(origin.join("nested")).expect("cria nested");
        fs::write(origin.join("a.txt"), b"aaa").expect("cria a.txt");
        fs::write(origin.join("nested/b.txt"), b"bbbbb").expect("cria b.txt");
        let dest = tempfile::tempdir().expect("cria destino");
        (work, dest)
    }

    #[test]
    fn detect_format_recognizes_supported_extensions() {
        assert_eq!(
            detect_format(Path::new("arquivo.zip")),
            Some(ArchiveFormat::Zip)
        );
        assert_eq!(
            detect_format(Path::new("arquivo.tar")),
            Some(ArchiveFormat::Tar)
        );
        assert_eq!(
            detect_format(Path::new("arquivo.tar.gz")),
            Some(ArchiveFormat::Tar)
        );
        assert_eq!(
            detect_format(Path::new("arquivo.tgz")),
            Some(ArchiveFormat::Tar)
        );
        assert_eq!(detect_format(Path::new("arquivo.7z")), None);
        assert_eq!(detect_format(Path::new("arquivo.rar")), None);
    }

    #[test]
    fn zip_roundtrip_preserves_files_and_nested_dirs() {
        let (work, dest) = tree();
        let archive = work.path().join("saida.zip");
        create_zip(&[work.path().join("origem")], &archive).expect("cria zip");

        extract(&archive, dest.path()).expect("extrai zip");
        assert_eq!(
            fs::read(dest.path().join("origem/a.txt")).expect("lê a"),
            b"aaa"
        );
        assert_eq!(
            fs::read(dest.path().join("origem/nested/b.txt")).expect("lê b"),
            b"bbbbb"
        );
    }

    #[test]
    fn zip_of_single_file_uses_file_name_as_entry() {
        let (work, dest) = tree();
        let archive = work.path().join("arquivo.zip");
        create_zip(&[work.path().join("origem/a.txt")], &archive).expect("cria zip");

        extract(&archive, dest.path()).expect("extrai zip");
        assert_eq!(fs::read(dest.path().join("a.txt")).expect("lê a"), b"aaa");
    }

    #[test]
    fn tar_gz_roundtrip_extracts_gzipped_tar() {
        let (work, dest) = tree();
        // Monta um .tar.gz real: tar sobre GzEncoder (flate2 puro Rust).
        let archive = work.path().join("saida.tar.gz");
        let file = fs::File::create(&archive).expect("cria tar.gz");
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        builder
            .append_dir_all("origem", work.path().join("origem"))
            .expect("popula tar.gz");
        let encoder = builder.into_inner().expect("finaliza builder");
        encoder.finish().expect("finaliza gzip");

        extract(&archive, dest.path()).expect("extrai tar.gz");
        assert_eq!(
            fs::read(dest.path().join("origem/a.txt")).expect("lê a"),
            b"aaa"
        );
        assert_eq!(
            fs::read(dest.path().join("origem/nested/b.txt")).expect("lê b"),
            b"bbbbb"
        );
    }

    #[test]
    fn tar_roundtrip_preserves_files_and_nested_dirs() {
        let (work, dest) = tree();
        let archive = work.path().join("saida.tar");
        create_tar(&[work.path().join("origem")], &archive).expect("cria tar");

        extract(&archive, dest.path()).expect("extrai tar");
        assert_eq!(
            fs::read(dest.path().join("origem/a.txt")).expect("lê a"),
            b"aaa"
        );
        assert_eq!(
            fs::read(dest.path().join("origem/nested/b.txt")).expect("lê b"),
            b"bbbbb"
        );
    }

    #[test]
    fn zip_slip_entry_is_rejected() {
        let work = tempfile::tempdir().expect("cria diretório temporário");
        let dest = tempfile::tempdir().expect("cria destino");
        let archive = work.path().join("malicioso.zip");

        let file = fs::File::create(&archive).expect("cria zip");
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        writer
            .start_file("../evil.txt", options)
            .expect("escreve entrada");
        writer.write_all(b"pwned").expect("escreve conteúdo");
        writer.finish().expect("finaliza zip");

        let error = extract(&archive, dest.path()).expect_err("zip-slip deve falhar");
        assert!(
            matches!(error, super::CoreError::Archive { .. }),
            "erro inesperado: {error:?}"
        );
        assert!(
            !work.path().join("evil.txt").exists(),
            "nada pode escapar do destino"
        );
    }

    #[test]
    fn missing_source_is_an_error() {
        let work = tempfile::tempdir().expect("cria diretório temporário");
        let missing = work.path().join("nao-existe.txt");
        let archive = work.path().join("saida.zip");
        assert!(create_zip(&[missing], &archive).is_err());
    }

    #[test]
    fn unsupported_extension_is_an_error() {
        let work = tempfile::tempdir().expect("cria diretório temporário");
        let archive = work.path().join("arquivo.7z");
        fs::write(&archive, b"nao importa").expect("cria arquivo");
        let dest = work.path().join("destino");
        assert!(extract(&archive, &dest).is_err(), "7z fica fora do escopo");
    }

    #[test]
    fn extract_rejects_archive_exceeding_entry_limit() {
        let (work, dest) = tree();
        let archive = work.path().join("saida.zip");
        create_zip(&[work.path().join("origem")], &archive).expect("cria zip");
        let limits = ExtractLimits {
            max_entries: 100,
            max_entry_bytes: 2, // b.txt tem 5 bytes
            max_total_bytes: 1024,
        };
        let error = extract_with_limits(&archive, dest.path(), &limits)
            .expect_err("entrada maior que o limite deve falhar");
        assert!(
            matches!(error, super::CoreError::Archive { .. }),
            "{error:?}"
        );
    }

    #[test]
    fn extract_rejects_archive_exceeding_total_limit() {
        let (work, dest) = tree();
        let archive = work.path().join("saida.zip");
        create_zip(&[work.path().join("origem")], &archive).expect("cria zip");
        let limits = ExtractLimits {
            max_entries: 100,
            max_entry_bytes: 1024,
            max_total_bytes: 4, // a.txt (3) + b.txt (5) > 4
        };
        assert!(extract_with_limits(&archive, dest.path(), &limits).is_err());
    }

    #[test]
    fn extract_rejects_too_many_entries() {
        let (work, dest) = tree();
        let archive = work.path().join("saida.tar");
        create_tar(&[work.path().join("origem")], &archive).expect("cria tar");
        let limits = ExtractLimits {
            max_entries: 1,
            max_entry_bytes: 1024,
            max_total_bytes: 1024,
        };
        assert!(extract_with_limits(&archive, dest.path(), &limits).is_err());
    }

    #[test]
    fn create_inside_source_is_rejected() {
        let (work, _dest) = tree();
        let origem = work.path().join("origem");
        let inside_zip = origem.join("dentro.zip");
        assert!(create_zip(std::slice::from_ref(&origem), &inside_zip).is_err());
        let inside_tar = origem.join("nested/dentro.tar");
        assert!(create_tar(&[origem], &inside_tar).is_err());
        // Fora da origem continua funcionando.
        assert!(create_zip(&[work.path().join("origem")], &work.path().join("fora.zip")).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn zip_rejects_fifo_source() {
        let work = tempfile::tempdir().expect("cria diretório");
        let fifo = work.path().join("pipe");
        let ok = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            return;
        }
        let archive = work.path().join("saida.zip");
        assert!(create_zip(&[fifo], &archive).is_err());
    }

    #[test]
    fn extract_creates_destination_when_missing() {
        let (work, _dest) = tree();
        let archive = work.path().join("saida.tar");
        create_tar(&[work.path().join("origem")], &archive).expect("cria tar");
        let novo = work.path().join("novo/destino");
        extract(&archive, &novo).expect("extrai criando destino");
        assert!(novo.join("origem/a.txt").is_file());
    }
}
