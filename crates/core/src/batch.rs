//! Renomeação em lote: expansão de padrões de nome.
//!
//! A expansão é pura (não toca no disco), o que permite pré-visualizar o
//! resultado a cada edição do padrão e testá-la sem fixtures.

/// Expande um padrão de renomeação para um arquivo.
///
/// Placeholders reconhecidos:
/// - `{name}`: nome sem a extensão;
/// - `{ext}`: extensão **com** o ponto (ex.: `.txt`), vazia quando ausente;
/// - `{n}`: contador 1-based com zeros à esquerda até a largura do total
///   (mínimo de dois dígitos; ex.: total `3` → `01`, `02`, `03`; total `120` →
///   `001`, `002`, …);
///
/// Placeholders desconhecidos permanecem literais.
pub fn apply_pattern(pattern: &str, name: &str, ext: &str, index: usize, total: usize) -> String {
    let width = total.max(1).to_string().len().max(2);
    let counter = format!("{index:0width$}");
    // Varredura única: valores inseridos nunca são reexaminados, então um
    // nome/extensão contendo "{n}" etc. permanece literal.
    let mut out = String::with_capacity(pattern.len() + name.len() + ext.len() + counter.len());
    let mut rest = pattern;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix("{name}") {
            out.push_str(name);
            rest = r;
        } else if let Some(r) = rest.strip_prefix("{ext}") {
            out.push_str(ext);
            rest = r;
        } else if let Some(r) = rest.strip_prefix("{n}") {
            out.push_str(&counter);
            rest = r;
        } else {
            // `rest` é não-vazio aqui (condição do `while`).
            let Some(ch) = rest.chars().next() else {
                break;
            };
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::apply_pattern;

    #[test]
    fn replaces_name_placeholder() {
        assert_eq!(apply_pattern("{name}", "foto", ".png", 1, 1), "foto");
    }

    #[test]
    fn replaces_extension_with_dot() {
        assert_eq!(
            apply_pattern("{name}-backup{ext}", "doc", ".txt", 1, 1),
            "doc-backup.txt"
        );
    }

    #[test]
    fn empty_extension_leaves_nothing() {
        assert_eq!(apply_pattern("{name}{ext}", "README", "", 1, 1), "README");
    }

    #[test]
    fn counter_pads_to_total_width() {
        assert_eq!(
            apply_pattern("foto-{n}{ext}", "foto", ".jpg", 1, 3),
            "foto-01.jpg"
        );
        assert_eq!(
            apply_pattern("foto-{n}{ext}", "foto", ".jpg", 3, 3),
            "foto-03.jpg"
        );
        assert_eq!(apply_pattern("{n}", "x", "", 7, 120), "007");
    }

    #[test]
    fn unknown_placeholder_is_kept_literal() {
        assert_eq!(
            apply_pattern("{name}-{desconhecido}", "a", "", 1, 1),
            "a-{desconhecido}"
        );
    }

    #[test]
    fn inserted_values_are_never_rescanned() {
        assert_eq!(apply_pattern("{name}", "{n}", ".txt", 3, 9), "{n}");
        assert_eq!(apply_pattern("{name}", "{ext}", ".txt", 3, 9), "{ext}");
        assert_eq!(apply_pattern("{name}", "{name}", ".txt", 3, 9), "{name}");
        // ext contendo {n} permanece literal
        assert_eq!(apply_pattern("a{ext}", "a", "{n}", 3, 9), "a{n}");
        assert_eq!(apply_pattern("{ext}{n}", "a", ".{n}", 3, 9), ".{n}03");
    }

    #[test]
    fn combines_all_placeholders() {
        assert_eq!(
            apply_pattern("{n}-{name}{ext}", "relatorio", ".pdf", 12, 99),
            "12-relatorio.pdf"
        );
    }
}
