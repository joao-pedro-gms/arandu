//! Estado de um painel (dual pane): diretório atual, entradas, seleção
//! por caminho, foco, navegação e recarga assíncrona.
//!
//! Extraído de `lib.rs` (#40) — tipos e `impl PanelState`. A pintura egui
//! dos painéis (`draw_panel`/`draw_row`/`draw_grid_cell`) permanece em
//! `lib.rs` por ora; campos são `pub(super)` para o módulo pai desenhar e
//! os testes acessarem sem expor a API fora do crate.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use arandu_core::fs::{CoreError, Entry, list_dir};

use super::{GRID_ROW_H, ROW_H};

/// Painel esquerdo ou direito.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum PanelSide {
    Left,
    Right,
}

impl PanelSide {
    pub(super) fn other(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

/// Ordenação visual da lista (a interação chega em etapa posterior).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortOrder {
    /// Nome ascendente, diretórios primeiro.
    #[default]
    NameAscending,
}

/// Modo de visualização de um painel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ViewMode {
    /// Lista detalhada (Nome/Tamanho/Modificado).
    #[default]
    List,
    /// Grade de ícones.
    Icons,
}

impl ViewMode {
    /// Nome curto do modo, traduzido (exibido na toolbar).
    pub(super) fn label(self) -> String {
        match self {
            Self::List => rust_i18n::t!("view_mode_list").into_owned(),
            Self::Icons => rust_i18n::t!("view_mode_icons").into_owned(),
        }
    }

    pub(super) fn toggled(self) -> Self {
        match self {
            Self::List => Self::Icons,
            Self::Icons => Self::List,
        }
    }
}

/// Cache do mapa `caminho -> tags` de um painel.
///
/// Evita `canonicalize` por entrada a cada frame: o mapa só é recalculado
/// quando as entradas do painel ou o `TagsStore` mudam.
pub(super) struct TagCache {
    pub(super) entries_generation: u64,
    pub(super) tags_generation: u64,
    pub(super) map: HashMap<String, Vec<String>>,
}

/// Resultado de uma recarga assíncrona de painel: geração, diretório e entradas.
type PanelLoad = (u64, PathBuf, Result<Vec<Entry>, CoreError>);

/// Estado de um painel.
pub struct PanelState {
    /// Diretório atual do painel.
    pub cwd: PathBuf,
    /// Entradas do diretório atual (já ordenadas por `list_dir`).
    pub entries: Vec<Entry>,
    /// Índice da seleção primária.
    pub selected: Option<usize>,
    /// Índice do item focado pelo teclado.
    pub focus: usize,
    /// Ordenação visual (sem interação nesta etapa).
    pub sort: SortOrder,
    /// Modo de visualização do painel.
    pub view_mode: ViewMode,
    /// Colunas da grade no último frame (usado pela navegação por teclado).
    pub(super) grid_cols: usize,

    /// Conjunto de itens selecionados por caminho (inclui `selected`).
    ///
    /// Guardar caminhos (e não índices) faz a seleção sobreviver a um
    /// `reload` que reordene/insera itens: `reload` retém os caminhos que
    /// ainda existem na nova listagem e recalcula `selected` a partir deles.
    pub(super) multi: BTreeSet<PathBuf>,
    /// Ordem em que os caminhos entraram na seleção (mais recente por último).
    ///
    /// É o que define a nova seleção ao desligar (`toggle`) o item atual:
    /// o item restante mais recentemente selecionado, não o menor índice.
    pub(super) selection_history: Vec<PathBuf>,
    /// Último caminho clicado com Ctrl (ligado ou desligado), para coerência
    /// entre foco e destaque da seleção.
    pub(super) last_toggled_path: Option<PathBuf>,
    /// Erro ao abrir o diretório atual.
    pub(super) error: Option<CoreError>,
    /// Último offset de scroll conhecido.
    pub(super) scroll_offset: f32,
    /// Altura visível da lista no último frame.
    pub(super) viewport_h: f32,
    /// Offset solicitado para o próximo frame (auto-scroll do foco).
    pub(super) pending_scroll: Option<f32>,
    /// Incrementada a cada recarga; invalida caches derivados das entradas.
    pub(super) entries_generation: u64,
    /// Geração da última recarga assíncrona pedida.
    pub(super) load_generation: u64,
    /// Recarga assíncrona em voo: `(geração, diretório, resultado)`.
    pub(super) load_receiver: Option<Receiver<PanelLoad>>,
    /// Caminho a focar quando a recarga em voo for aplicada (quick-open).
    pub(super) pending_reveal: Option<PathBuf>,
}

impl PanelState {
    pub(super) fn new(cwd: PathBuf) -> Self {
        let mut panel = Self {
            cwd,
            entries: Vec::new(),
            selected: None,
            focus: 0,
            sort: SortOrder::default(),
            view_mode: ViewMode::default(),
            grid_cols: 1,
            multi: BTreeSet::new(),
            selection_history: Vec::new(),
            last_toggled_path: None,
            error: None,
            scroll_offset: 0.0,
            viewport_h: 0.0,
            pending_scroll: None,
            entries_generation: 0,
            load_generation: 0,
            load_receiver: None,
            pending_reveal: None,
        };
        // Carga inicial síncrona na startup (os testes diretos de painel
        // assumem entradas prontas); recargas posteriores são assíncronas.
        panel.reload_sync();
        panel
    }

    /// Recarrega a listagem do diretório atual.
    ///
    /// A seleção por caminho é retida: caminhos que ainda existem na nova
    /// listagem continuam selecionados (mesmo que o índice tenha mudado) e
    /// `selected` é recalculado a partir do caminho anteriormente primário
    /// (ou do restante mais recente no histórico). O foco continua sendo
    /// apenas grampeado por índice ao tamanho da nova listagem.
    /// Recarga síncrona (usada só na carga inicial do painel).
    pub(super) fn reload_sync(&mut self) {
        let result = list_dir(&self.cwd);
        self.apply_load(result);
    }

    /// Recarga assíncrona: dispara `list_dir` em background e mantém as
    /// entradas atuais visíveis até o resultado ser aplicado por
    /// [`Self::pump_load`]. Nunca bloqueia a thread de UI.
    pub(super) fn reload(&mut self) {
        self.load_generation = self.load_generation.wrapping_add(1);
        let generation = self.load_generation;
        let dir = self.cwd.clone();
        let (sender, receiver) = mpsc::channel();
        self.load_receiver = Some(receiver);
        std::thread::spawn(move || {
            let result = list_dir(&dir);
            let _ = sender.send((generation, dir, result));
        });
    }

    /// Aplica o resultado de uma recarga (seja ela síncrona ou drenada do
    /// canal assíncrono), retendo a seleção por caminho.
    pub(super) fn apply_load(&mut self, result: Result<Vec<Entry>, CoreError>) {
        self.entries_generation = self.entries_generation.wrapping_add(1);
        match result {
            Ok(entries) => {
                let previous_selected = self
                    .selected
                    .and_then(|index| self.entries.get(index))
                    .map(|entry| entry.path.clone());
                self.entries = entries;
                self.error = None;
                let present: BTreeSet<PathBuf> = self
                    .entries
                    .iter()
                    .map(|entry| entry.path.clone())
                    .collect();
                self.multi.retain(|path| present.contains(path));
                self.selection_history
                    .retain(|path| self.multi.contains(path));
                if self
                    .last_toggled_path
                    .as_ref()
                    .is_some_and(|path| !present.contains(path))
                {
                    self.last_toggled_path = None;
                }
                self.selected = previous_selected
                    .filter(|path| self.multi.contains(path))
                    .and_then(|path| self.entries.iter().position(|entry| entry.path == path))
                    .or_else(|| {
                        self.selection_history
                            .iter()
                            .rev()
                            .find(|path| self.multi.contains(*path))
                            .and_then(|path| {
                                self.entries.iter().position(|entry| entry.path == *path)
                            })
                    })
                    .or_else(|| {
                        self.entries
                            .iter()
                            .position(|entry| self.multi.contains(&entry.path))
                    });
                if self.focus >= self.entries.len() {
                    self.focus = self.entries.len().saturating_sub(1);
                }
                self.pending_scroll = Some(0.0);
            }
            Err(err) => {
                self.entries.clear();
                self.error = Some(err);
                self.selected = None;
                self.multi.clear();
                self.selection_history.clear();
                self.last_toggled_path = None;
                self.focus = 0;
            }
        }
        if let Some(target) = self.pending_reveal.take()
            && let Some(index) = self.entries.iter().position(|entry| entry.path == target)
        {
            self.select(index, false);
            self.ensure_focus_visible();
        }
    }

    /// Drena a recarga assíncrona em voo, se houver resultado pronto.
    /// Resultados de uma geração/diretório superado são descartados.
    pub(super) fn pump_load(&mut self) {
        let Some(receiver) = self.load_receiver.as_ref() else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.load_receiver = None;
                return;
            }
        };
        self.load_receiver = None;
        let (generation, dir, entries) = result;
        if generation != self.load_generation || dir != self.cwd {
            return;
        }
        self.apply_load(entries);
    }

    /// Navega para um diretório, recarregando a listagem.
    pub(super) fn navigate_to(&mut self, path: PathBuf) {
        self.cwd = path;
        self.reload();
        self.ensure_focus_visible();
    }

    /// Sobe para o diretório pai, se existir.
    pub(super) fn go_up(&mut self) {
        if let Some(parent) = self.cwd.parent() {
            let parent = parent.to_path_buf();
            self.navigate_to(parent);
        }
    }

    /// Navega para o diretório pai de `path` e foca a entrada, se presente.
    ///
    /// Usado pelo quick-open: o item vem do índice global e pode estar em
    /// qualquer lugar da árvore.
    pub(super) fn reveal_path(&mut self, path: &Path) {
        if let Some(parent) = path.parent()
            && parent != self.cwd
        {
            self.navigate_to(parent.to_path_buf());
        }
        if let Some(index) = self.entries.iter().position(|entry| entry.path == path) {
            self.select(index, false);
            self.ensure_focus_visible();
        } else if self.load_receiver.is_some() {
            // A listagem do diretório ainda está em voo: focar quando aplicar.
            self.pending_reveal = Some(path.to_path_buf());
        }
    }

    /// Aplica um clique (com Ctrl = toggle) na linha `index`.
    pub(super) fn select(&mut self, index: usize, ctrl: bool) {
        let Some(entry) = self.entries.get(index) else {
            return;
        };
        let path = entry.path.clone();
        if ctrl {
            self.last_toggled_path = Some(path.clone());
            if self.multi.remove(&path) {
                self.selection_history.retain(|p| p != &path);
                if self.selected == Some(index) {
                    // Item primário desligado: a seleção migra para o item
                    // restante mais recentemente selecionado (histórico),
                    // nunca para o menor índice/caminho restante.
                    self.selected = self
                        .selection_history
                        .iter()
                        .rev()
                        .find(|p| self.multi.contains(*p))
                        .and_then(|p| self.entries.iter().position(|entry| entry.path == *p))
                        .or_else(|| {
                            self.entries
                                .iter()
                                .position(|entry| self.multi.contains(&entry.path))
                        });
                }
            } else {
                self.multi.insert(path.clone());
                self.selection_history.retain(|p| p != &path);
                self.selection_history.push(path);
                self.selected = Some(index);
            }
        } else {
            self.multi.clear();
            self.selection_history.clear();
            self.selection_history.push(path.clone());
            self.last_toggled_path = Some(path.clone());
            self.multi.insert(path);
            self.selected = Some(index);
        }
        self.focus = index;
    }

    /// Abre a entrada `index`: diretórios são navegados, arquivos selecionados.
    pub(super) fn open(&mut self, index: usize) {
        let Some(entry) = self.entries.get(index) else {
            return;
        };
        if entry.is_dir {
            let path = entry.path.clone();
            self.navigate_to(path);
        } else {
            self.select(index, false);
        }
    }

    /// Abre o item focado (Enter): diretórios navegam, arquivos são selecionados.
    ///
    /// As setas alteram apenas o foco (como no spec), então o Enter usa o foco
    /// — que acompanha a seleção quando ela vem do mouse.
    pub(super) fn open_focused(&mut self) {
        self.open(self.focus);
    }

    /// Move o foco do teclado e garante que a linha fique visível.
    pub(super) fn move_focus(&mut self, delta: isize) {
        if self.entries.is_empty() {
            self.focus = 0;
            return;
        }
        let last = self.entries.len() - 1;
        let target = (self.focus as isize + delta).clamp(0, last as isize) as usize;
        self.focus = target;
        self.ensure_focus_visible();
    }

    /// Move o foco uma linha inteira da grade (para cima/baixo no modo ícones).
    pub(super) fn move_focus_row(&mut self, delta: isize) {
        let cols = self.grid_cols.max(1) as isize;
        self.move_focus(delta * cols);
    }

    /// Move o foco uma célula na grade (para os lados no modo ícones).
    pub(super) fn move_focus_column(&mut self, delta: isize) {
        self.move_focus(delta);
    }

    /// Alterna entre lista e ícones, reposicionando o scroll para o foco.
    pub fn toggle_view_mode(&mut self) {
        self.view_mode = self.view_mode.toggled();
        self.ensure_focus_visible();
    }

    /// Pede ao próximo frame que ajuste o scroll para mostrar o foco.
    pub(super) fn ensure_focus_visible(&mut self) {
        let (row_h, cols) = match self.view_mode {
            ViewMode::List => (ROW_H, 1),
            ViewMode::Icons => (GRID_ROW_H, self.grid_cols.max(1)),
        };
        let row = self.focus / cols;
        let top = row as f32 * row_h;
        let bottom = top + row_h;
        let view_h = self.viewport_h.max(row_h);
        let mut offset = self.scroll_offset;
        if top < offset {
            offset = top;
        } else if bottom > offset + view_h {
            offset = bottom - view_h;
        }
        self.pending_scroll = Some(offset.max(0.0));
    }

    /// Quantidade de itens selecionados.
    pub(super) fn selected_count(&self) -> usize {
        self.multi.len()
    }

    /// Caminhos explicitamente selecionados, na ordem da listagem.
    ///
    /// Sem seleção explícita retorna vazio — NÃO há fallback silencioso para
    /// o item focado. Operações destrutivas/de transferência (excluir,
    /// copiar, mover, renomear, tags, checksums, plugins) consomem isto e
    /// devem avisar o usuário para selecionar primeiro. O fallback para o
    /// focado existe apenas em [`Self::selected_or_focused_paths`], usado
    /// pelos fluxos de abertura de item único (abrir com/default), e nos
    /// fluxos que já lêem `focus` diretamente (Enter/abrir, revelar,
    /// extrair, preview).
    pub(super) fn selected_paths(&self) -> Vec<PathBuf> {
        self.entries
            .iter()
            .filter(|entry| self.multi.contains(&entry.path))
            .map(|entry| entry.path.clone())
            .collect()
    }

    /// Seleção explícita ou, na ausência dela, o item focado.
    ///
    /// Reservado ao fluxo documentado de item único de *abrir*
    /// (`open_with`/`open_with_default`): abrir é não-destrutivo e o foco é
    /// o alvo natural, como no Enter. Nunca usar em operações
    /// destrutivas/de transferência.
    pub(super) fn selected_or_focused_paths(&self) -> Vec<PathBuf> {
        let selected = self.selected_paths();
        if !selected.is_empty() {
            return selected;
        }
        self.entries
            .get(self.focus)
            .map(|entry| vec![entry.path.clone()])
            .unwrap_or_default()
    }

    /// Diretório atual e listagem, para a status bar.
    pub(super) fn item_count(&self) -> usize {
        self.entries.len()
    }
}
