# Changelog

Todas as mudanças notáveis do Arandu são documentadas aqui. O formato segue o espírito do [Keep a Changelog](https://keepachangelog.com/pt-BR/1.1.0/) e o versionamento é [SemVer](https://semver.org/lang/pt-BR/) em fase 0.x.

## [Unreleased]

Auditoria completa de código (review pesado em todo o workspace) — correções de segurança, corretude, performance e CI, com issues #26–#41 rastreadas no GitHub.

### Segurança

- **Plugins**: sandbox Lua agora usa allowlist explícita de bibliotecas (`package`/`require`/`os`/`io`/`debug` indisponíveis), com caps de plugins/tamanho e deadline de wall-clock
- **Sync de config**: importação com limites de entradas/tamanho, allowlist de itens, rejeição de archive vazio, validação dos TOMLs antes da troca e staging sem caminho previsível; exportação recusa symlinks e destino dentro da origem
- **Git**: `stage`/`checkout` rejeitam traversal (`..`, absolutos, symlinks escapando da raiz), colisão com arquivos não rastreados e conflitos D/F; índice corrompido não é mais substituído por índice vazio; subprocesso `git` roda com ambiente sanitizado (sem `GIT_DIR` etc.)
- **Arquivos compactados**: limites anti-bomba na extração (entradas/tamanho/total), destino dentro da origem rejeitado na criação, FIFO/não-regulares rejeitados
- **Preview**: dimensões da imagem validadas antes do decode completo (anti pixel-bomb); arquivos FIFO não travam mais preview/hash

### Corrigido

- Extração de `.tar.gz`/`.tgz` volta a funcionar (antes detectada mas sempre falhava)
- `commit` recusa índice com conflitos e commit inicial vazio; `stash_pop` por prefixo ambíguo é erro (id completo exposto)
- Config: saves atômicos (temp + rename), campos desconhecidos no TOML são erro em vez de descarte silencioso, validação também na escrita, chaves `open_with` normalizadas
- Keymap: `Ctrl+G` e `Ctrl+Shift+G` não colidem mais; validação detecta bindings duplicados e listas vazias
- Nomes de arquivo não-UTF8 aparecem na listagem e no quick-open em vez de sumirem
- Rename em lote: expansão de `{name}`/`{ext}`/`{n}` em passada única (valores inseridos não são re-substituídos)
- UI: falhas de enfileiramento de operações são visíveis (undo não some nem menta sucesso), painéis recarregam após cancelamento/erro, abas Git não ficam obsoletas após descarte de resultado

### Performance

- Indexação: query normalizada uma vez por busca, seleção top-k, scorer tenta alinhamentos forward/backward com bônus camelCase
- Cópia de arquivos em chunks com cancelamento responsivo; ordenação de diretórios sem alocação por comparação

### CI / Build

- Actions pinadas por SHA, `permissions: contents: read` no CI, `--locked` em todo o pipeline, cache sem gravação em PR/release, checksums `SHA256SUMS` nos releases, reexecução do release idempotente
- Artefato macOS renomeado para `arandu-macos-arm64.tar.gz` (o binário sempre foi arm64, não universal)
- `cargo deny` endurecido (`yanked`/`wildcards` como erro) e lockfile atualizado (fecha advisories de `url`/`serde_json`, remove yanked)
- Lints de workspace: `expect_used`/`unwrap_used`/`panic` em warn (zero ocorrências em produção, fora o shim documentado da fila)
- Dependabot (actions + cargo) e job de paridade de locales en × pt-BR
- **Segunda rodada da auditoria** (residuais das issues #28/#31/#35/#36/#37): quarentena de config inválido com notice na inicialização; extração sem sobrescrita, com limpeza de parciais e defesa contra symlink no destino; índice sobre snapshot `Arc` com `ScanOutcome` (truncado/cancelado/erro de raiz) refletido no quick-open; seleção por caminho (sobrevive a reloads, sem fallback silencioso ao item focado); batch rename que nunca sobrescreve; mutações Git e listagem de diretórios fora da UI thread; extração de `util.rs` e `theme.rs` do monolito da UI

## [0.1.0] - 2026-11-11

Primeira versão funcional. Todas as fases do roadmap inicial estão completas.

### Adicionado

- **Navegação dual pane** com splitter redimensionável, breadcrumb com ancestrais, seleção múltipla e virtualização de listas
- **Modos de visualização**: lista detalhada e grade de ícones (Ctrl+1)
- **Operações de arquivo**: copiar/mover/renomear/excluir com fila sequencial, barra de progresso, cancelamento, **undo** (Ctrl+Z) e lixeira do SO
- **Previews** (F3): texto com syntax highlight (syntect), imagens, Markdown, PDF (pdfrum), CSV, JSON e visualização hexadecimal
- **Painel Git** (Ctrl+G): status, staging visual, commit, log gráfico (Ctrl+Shift+G), blame, branches e stashes — via gix
- **Quick-open** global (Ctrl+P): indexação em background com busca fuzzy estilo fzf e revelação no painel
- **Tags** nos arquivos (F4) com editor e chips na listagem
- **Ferramentas**: checksums SHA-256/MD5 (F9), rename em lote com padrões (F7), compressão/extração zip/tar (F8/F10)
- **Abrir com** (F11/Shift+F11): app configurado por extensão ou app padrão do SO
- **Temas TOML** declarativos com herança do tema base e ciclagem (Ctrl+T)
- **Keymap redefinível** em TOML com presets default e Vim
- **Hints dinâmicos** de atalhos na status bar e cheatsheet (F1)
- **API de plugins** Lua/Luau sandboxed (mlua) com comandos registráveis
- **i18n** desde o dia 1 (pt-BR/en)
- **Sync de config** entre máquinas via export/import tar.gz (`--export-config` / `--import-config`)
- CLI: `--help`, export/import de config
- CI: fmt, clippy `-D warnings`, testes e build em Ubuntu/Windows/macOS + containers Fedora/Arch, MSRV (N-2), cargo-deny, cargo-hack feature-powerset e screenshot tests com lavapipe

[0.1.0]: https://github.com/joao-pedro-gms/arandu/releases/tag/v0.1.0
