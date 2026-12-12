//! Estado de um painel (dual pane): diretório atual, entradas, seleção
//! por caminho, foco, navegação e recarga assíncrona.
//!
//! Extraído de `lib.rs` (#40) — tipos e `impl PanelState`. A pintura egui
//! dos painéis (`draw_panel`/`draw_row`/`draw_grid_cell`) permanece em
//! `lib.rs` por ora; campos são `pub(super)` para o módulo pai desenhar e
//! os testes acessarem sem expor a API fora do crate.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use arandu_core::fs::{CoreError, Entry, format_size, list_dir};

use super::jobs::Job;
use super::{GRID_ROW_H, ROW_H};

use egui::{
    Align, Align2, Color32, FontId, Label, Layout, Rect, RichText, ScrollArea, Sense, Stroke,
    StrokeKind, Ui, UiBuilder, pos2, vec2,
};

use super::util::{
    breadcrumb_color, breadcrumb_label, compact_grid_name, format_modified, secondary_color,
    visible_breadcrumb, with_alpha,
};
use super::{
    CELL_GAP, CELL_W, COLUMN_HEADER_H, GRID_NAME_H, HEADER_H, ICON_SIZE, MODIFIED_COL_W,
    SELECTION_ALPHA, SIZE_COL_W,
};
use super::{draw_empty, draw_error};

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
    pub(super) load_job: Job<PanelLoad>,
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
            load_job: Job::default(),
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
        self.load_job.spawn(move || {
            let result = list_dir(&dir);
            (generation, dir, result)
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
        let Some((generation, dir, entries)) = self.load_job.poll() else {
            return;
        };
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
        } else if self.load_job.is_running() {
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

/// Desenha um painel completo e devolve se o usuário interagiu com ele.
pub(super) fn draw_panel(
    ui: &mut Ui,
    rect: Rect,
    panel: &mut PanelState,
    side: PanelSide,
    active: bool,
    accent: Color32,
    tags: &HashMap<String, Vec<String>>,
) -> bool {
    // Owned é necessário: os closures abaixo recebem `&mut Ui`, então não dá
    // para manter `ui.visuals()` (borrow imutável) vivo durante o corpo.
    let visuals = ui.visuals().clone();
    let mut interacted = false;

    ui.scope_builder(UiBuilder::new().max_rect(rect.shrink(1.0)), |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.set_width((rect.width() - 2.0).max(1.0));

        let header = ui.allocate_ui_with_layout(
            vec2(ui.available_width(), HEADER_H),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.add_space(6.0);
                let ancestors: Vec<PathBuf> =
                    panel.cwd.ancestors().map(Path::to_path_buf).collect();
                let mut navigate = None;

                for (position, ancestor) in visible_breadcrumb(&ancestors).iter().enumerate() {
                    if position > 0 {
                        ui.label(RichText::new(">").color(secondary_color(&visuals, active)));
                    }
                    let is_current = *ancestor == panel.cwd;
                    let text = breadcrumb_label(ancestor);
                    if is_current {
                        // O diretório atual é o "título" do painel: forte e
                        // atenuado quando o painel não está ativo.
                        let color = if active {
                            visuals.text_color()
                        } else {
                            with_alpha(visuals.text_color(), 153)
                        };
                        ui.label(RichText::new(text).strong().color(color));
                    } else {
                        let response = ui.add(
                            Label::new(RichText::new(text).color(breadcrumb_color(active, accent)))
                                .sense(Sense::CLICK),
                        );
                        if response.clicked() {
                            navigate = Some(ancestor.clone());
                        }
                    }
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(4.0);
                    let drop_down = ui.add(
                        Label::new(RichText::new("v").color(secondary_color(&visuals, active)))
                            .sense(Sense::CLICK),
                    );
                    egui::Popup::menu(&drop_down).show(|ui| {
                        for ancestor in &ancestors {
                            let label = breadcrumb_label(ancestor);
                            if ui.add(Label::new(label).sense(Sense::CLICK)).clicked() {
                                navigate = Some(ancestor.clone());
                                ui.close();
                            }
                        }
                    });
                });

                navigate
            },
        );

        if active {
            ui.painter().hline(
                header.response.rect.x_range(),
                header.response.rect.bottom() - 1.0,
                Stroke::new(2.0, accent),
            );
        } else {
            // Realce discreto do painel inativo: texto muted com alpha, em vez
            // de competir com o accent do painel ativo.
            ui.painter().hline(
                header.response.rect.x_range(),
                header.response.rect.bottom() - 1.0,
                Stroke::new(1.0, with_alpha(visuals.weak_text_color(), 120)),
            );
        }

        if let Some(path) = header.inner {
            panel.navigate_to(path);
            interacted = true;
        }

        // Cabeçalho de colunas (apenas no modo lista).
        if panel.view_mode == ViewMode::List {
            let (column_rect, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), COLUMN_HEADER_H), Sense::hover());
            paint_columns(ui, column_rect, &visuals, active);
        }

        if let Some(error) = &panel.error {
            draw_error(ui, error, &visuals);
            return;
        }

        if panel.entries.is_empty() {
            draw_empty(ui, &visuals);
            return;
        }

        let scroll = ScrollArea::vertical()
            .id_salt(("list", side))
            .auto_shrink([false, false]);
        let scroll = if let Some(offset) = panel.pending_scroll.take() {
            scroll.vertical_scroll_offset(offset)
        } else {
            scroll
        };

        let focused = panel.focus;
        // Atualiza a contagem de colunas antes de emprestar `panel` para as
        // closures de desenho (evita clonar `panel.multi` a cada frame).
        let grid_cols = if matches!(panel.view_mode, ViewMode::Icons) {
            let width = ui.available_width();
            let cols = (((width + CELL_GAP) / (CELL_W + CELL_GAP)).floor() as usize).max(1);
            panel.grid_cols = cols;
            cols
        } else {
            1
        };
        let active_selection = &panel.multi;
        let mut action = None;

        let output = match panel.view_mode {
            ViewMode::List => {
                let entries = &panel.entries;
                let selection = active_selection;
                scroll.show_rows(ui, ROW_H, entries.len(), |ui, range| {
                    for index in range {
                        let entry = &entries[index];
                        let selected = selection.contains(&entry.path);
                        let style = RowStyle {
                            selected,
                            focused: focused == index,
                            active,
                            accent,
                            dim: !active,
                        };
                        if let Some(row_action) =
                            draw_row(ui, entry, index, &style, &visuals, side, tags)
                        {
                            action = Some(row_action);
                        }
                    }
                })
            }
            ViewMode::Icons => {
                let cols = grid_cols;
                let rows = panel.entries.len().div_ceil(cols);
                let entries = &panel.entries;
                let selection = active_selection;
                scroll.show_rows(ui, GRID_ROW_H, rows, |ui, range| {
                    for row in range {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = CELL_GAP;
                            for column in 0..cols {
                                let index = row * cols + column;
                                let Some(entry) = entries.get(index) else {
                                    break;
                                };
                                let selected = selection.contains(&entry.path);
                                let style = RowStyle {
                                    selected,
                                    focused: focused == index,
                                    active,
                                    accent,
                                    dim: !active,
                                };
                                if let Some(row_action) =
                                    draw_grid_cell(ui, entry, index, &style, &visuals, side)
                                {
                                    action = Some(row_action);
                                }
                            }
                        });
                    }
                })
            }
        };

        panel.scroll_offset = output.state.clamped_offset().y;
        panel.viewport_h = output.inner_rect.height();

        match action {
            Some(RowAction::Click { index, ctrl }) => {
                panel.select(index, ctrl);
                interacted = true;
            }
            Some(RowAction::Open { index }) => {
                panel.open(index);
                interacted = true;
            }
            None => {}
        }
    });

    let stroke = if active {
        Stroke::new(1.0, accent)
    } else {
        Stroke::new(1.0, with_alpha(visuals.weak_text_color(), 120))
    };
    ui.painter()
        .rect_stroke(rect, 0.0, stroke, StrokeKind::Inside);

    interacted
}

/// Pinta o cabeçalho das três colunas dentro de `rect`.
pub(super) fn paint_columns(ui: &mut Ui, rect: Rect, visuals: &egui::Visuals, active: bool) {
    let left = rect.left() + 6.0;
    let right = rect.right() - 6.0;
    let modified_right = right;
    let size_right = modified_right - MODIFIED_COL_W;
    let center_y = rect.center().y;
    let small = FontId::proportional(12.5);
    let weak = secondary_color(visuals, active);

    ui.painter().text(
        pos2(left, center_y),
        Align2::LEFT_CENTER,
        rust_i18n::t!("column_name"),
        small.clone(),
        weak,
    );
    ui.painter().text(
        pos2(size_right, center_y),
        Align2::RIGHT_CENTER,
        rust_i18n::t!("column_size"),
        small.clone(),
        weak,
    );
    ui.painter().text(
        pos2(modified_right, center_y),
        Align2::RIGHT_CENTER,
        rust_i18n::t!("column_modified"),
        small,
        weak,
    );
}

/// Estilo visual de uma linha.
pub(super) struct RowStyle {
    selected: bool,
    focused: bool,
    active: bool,
    accent: Color32,
    dim: bool,
}

/// Ação resultante de interação com uma linha.
pub(super) enum RowAction {
    Click { index: usize, ctrl: bool },
    Open { index: usize },
}

/// Desenha uma linha da lista, com fundo de seleção e foco.
pub(super) fn draw_row(
    ui: &mut Ui,
    entry: &Entry,
    index: usize,
    style: &RowStyle,
    visuals: &egui::Visuals,
    side: PanelSide,
    tags: &HashMap<String, Vec<String>>,
) -> Option<RowAction> {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, ROW_H), Sense::hover());
    let id = ui.make_persistent_id(("entry", side, &entry.path));
    let response = ui.interact(rect, id, Sense::CLICK);
    // Acessibilidade: papel de item de lista com nome e estado de seleção;
    // o caminho completo vai na descrição (tooltip), útil p/ nomes truncados.
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::ListItem,
            true,
            style.selected,
            entry.name.clone(),
        )
    });
    let response = response.on_hover_text(entry.path.display().to_string());

    let left = rect.left() + 6.0;
    let right = rect.right() - 6.0;
    let modified_right = right;
    let size_right = modified_right - MODIFIED_COL_W;
    let mut name_right = size_right - SIZE_COL_W - 8.0;

    let text_color = visuals.text_color();
    let secondary = if style.dim {
        with_alpha(secondary_color(visuals, true), 153)
    } else {
        secondary_color(visuals, style.active)
    };

    {
        let painter = ui.painter();
        if style.selected {
            painter.rect_filled(rect, 0.0, with_alpha(style.accent, SELECTION_ALPHA));
        } else if response.hovered() {
            painter.rect_filled(rect, 0.0, visuals.widgets.hovered.weak_bg_fill);
        }

        let size_text = if entry.is_dir {
            String::from("-")
        } else {
            format_size(entry.size)
        };
        painter.text(
            pos2(size_right, rect.center().y),
            Align2::RIGHT_CENTER,
            size_text,
            FontId::proportional(12.5),
            secondary,
        );
        painter.text(
            pos2(modified_right, rect.center().y),
            Align2::RIGHT_CENTER,
            format_modified(entry.modified),
            FontId::proportional(12.5),
            secondary,
        );

        if style.focused && style.active {
            painter.rect_stroke(
                rect,
                0.0,
                Stroke::new(1.0, style.accent),
                StrokeKind::Inside,
            );
        }
    }

    if let Some(entry_tags) = tags.get(entry.path.to_string_lossy().as_ref()) {
        name_right = draw_tag_chips(
            ui,
            left,
            name_right,
            rect.top(),
            rect.bottom(),
            entry_tags,
            visuals,
        );
    }

    let name_rect = Rect::from_min_max(
        pos2(left, rect.top()),
        pos2(name_right.max(left + 1.0), rect.bottom()),
    );
    let mut name_ui = ui.new_child(
        UiBuilder::new()
            .max_rect(name_rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    let name = if entry.is_dir {
        format!("{}/", entry.name)
    } else {
        entry.name.clone()
    };
    let mut text = RichText::new(name).size(14.0).color(text_color);
    if entry.is_dir {
        text = text.strong();
    }
    // `selectable(false)` impede que o clique no texto seja consumido pelo
    // Label: quem trata o clique é a linha inteira (`response`).
    name_ui.add(Label::new(text).truncate().selectable(false));

    if response.double_clicked() {
        return Some(RowAction::Open { index });
    }
    if response.clicked() {
        let ctrl = response.ctx.input(|input| input.modifiers.ctrl);
        return Some(RowAction::Click { index, ctrl });
    }
    None
}

/// Desenha uma célula da grade (modo ícones), com seleção e foco.
pub(super) fn draw_grid_cell(
    ui: &mut Ui,
    entry: &Entry,
    index: usize,
    style: &RowStyle,
    visuals: &egui::Visuals,
    side: PanelSide,
) -> Option<RowAction> {
    let (rect, _) = ui.allocate_exact_size(vec2(CELL_W, GRID_ROW_H), Sense::hover());
    let id = ui.make_persistent_id(("grid", side, &entry.path));
    let response = ui.interact(rect, id, Sense::CLICK);
    // Acessibilidade: papel de item de lista com nome e estado de seleção;
    // o caminho completo vai na descrição (tooltip), útil p/ nomes truncados.
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::ListItem,
            true,
            style.selected,
            entry.name.clone(),
        )
    });
    let response = response.on_hover_text(entry.path.display().to_string());

    if style.selected {
        ui.painter()
            .rect_filled(rect, 4.0, with_alpha(style.accent, SELECTION_ALPHA));
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, 4.0, visuals.widgets.hovered.weak_bg_fill);
    }

    let text_color = if style.dim {
        with_alpha(visuals.text_color(), 153)
    } else {
        visuals.text_color()
    };
    // O accent vem do tema (aplicado em `apply_theme`); nada hardcoded.
    let icon_color = if entry.is_dir {
        visuals.selection.stroke.color
    } else {
        text_color
    };
    let icon = if entry.is_dir { "🗀" } else { "🗋" };
    ui.painter().text(
        pos2(rect.center().x, rect.top() + ICON_SIZE * 0.5 + 8.0),
        Align2::CENTER_CENTER,
        icon,
        FontId::proportional(ICON_SIZE),
        icon_color,
    );

    let name_rect = Rect::from_min_max(
        pos2(rect.left() + 4.0, rect.top() + ICON_SIZE + 12.0),
        pos2(
            rect.right() - 4.0,
            rect.top() + ICON_SIZE + 12.0 + GRID_NAME_H,
        ),
    );
    let mut name_ui = ui.new_child(
        UiBuilder::new()
            .max_rect(name_rect)
            .layout(Layout::top_down(Align::Center)),
    );
    let name = if entry.is_dir {
        format!("{}/", entry.name)
    } else {
        entry.name.clone()
    };
    let display = compact_grid_name(&name);
    // `wrap()` quebra em até duas linhas; a área de recorte limita o excesso.
    name_ui.add(
        Label::new(RichText::new(display).size(12.0).color(text_color))
            .wrap()
            .selectable(false),
    );

    if style.focused && style.active {
        ui.painter().rect_stroke(
            rect,
            4.0,
            Stroke::new(1.0, style.accent),
            StrokeKind::Inside,
        );
    }

    if response.double_clicked() {
        return Some(RowAction::Open { index });
    }
    if response.clicked() {
        let ctrl = response.ctx.input(|input| input.modifiers.ctrl);
        return Some(RowAction::Click { index, ctrl });
    }
    None
}

/// Desenha chips de tags antes das colunas de Tamanho/Modificado.
///
/// Mostra no máximo três tags e um `+N` para o restante. Devolve a borda
/// direita disponível para o nome; se não houver largura suficiente, não
/// desenha nada e devolve `name_right` inalterado. As cores vêm de
/// `visuals` (fundo `faint_bg_color`, texto fraco), como o resto da UI.
pub(super) fn draw_tag_chips(
    ui: &mut Ui,
    left: f32,
    name_right: f32,
    top: f32,
    bottom: f32,
    tags: &[String],
    visuals: &egui::Visuals,
) -> f32 {
    const MAX_CHIPS: usize = 3;
    const CHIP_H: f32 = 14.0;
    const CHIP_PAD: f32 = 5.0;
    const CHIP_GAP: f32 = 4.0;
    const MIN_NAME_W: f32 = 80.0;

    let mut labels: Vec<String> = tags.iter().take(MAX_CHIPS).cloned().collect();
    if tags.len() > MAX_CHIPS {
        labels.push(format!("+{}", tags.len() - MAX_CHIPS));
    }
    if labels.is_empty() {
        return name_right;
    }

    let font = FontId::proportional(11.0);
    let color = visuals.weak_text_color();
    let widths: Vec<f32> = labels
        .iter()
        .map(|label| {
            ui.painter()
                .layout_no_wrap(label.clone(), font.clone(), color)
                .size()
                .x
        })
        .collect();
    let total = widths
        .iter()
        .map(|width| width + 2.0 * CHIP_PAD)
        .sum::<f32>()
        + CHIP_GAP * labels.len().saturating_sub(1) as f32;

    if name_right - total - 6.0 - left < MIN_NAME_W {
        return name_right;
    }

    let mut x = name_right - total;
    let center_y = (top + bottom) / 2.0;
    {
        let painter = ui.painter();
        for (label, width) in labels.iter().zip(widths.iter()) {
            let chip = Rect::from_min_size(
                pos2(x, center_y - CHIP_H / 2.0),
                vec2(width + 2.0 * CHIP_PAD, CHIP_H),
            );
            painter.rect_filled(chip, CHIP_H / 2.0, visuals.faint_bg_color);
            painter.text(
                chip.center(),
                Align2::CENTER_CENTER,
                label,
                font.clone(),
                color,
            );
            x += width + 2.0 * CHIP_PAD + CHIP_GAP;
        }
    }

    name_right - total - 6.0
}
