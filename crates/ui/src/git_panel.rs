//! Painel Git: estado, consultas/mutações em background e pintura das abas
//! (Status, Log, Blame, Branches, Stashes).
//!
//! Extraído de `lib.rs` (#40). Os diálogos Git (criar branch, stash, confirmações)
//! continuam desenhados pela infraestrutura de diálogos em `lib.rs`, que usa
//! os tipos daqui via `pub(super)`.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::Instant;

use arandu_config::Action;
use arandu_git::{
    BlameLine, BranchInfo, CommitInfo, DEFAULT_BLAME_LINES, DEFAULT_LOG_LIMIT, FileStatus,
    GitError, GitStatus, Repo, StashInfo, render_graph,
};
use egui::{Align, Label, Layout, Rect, RichText, ScrollArea, Sense, Ui, UiBuilder, pos2, vec2};

use super::AranduApp;
use super::preview::draw_preview_centered;
use super::util::{action_description, git_error_text, status_glyph};
use super::{GIT_COMMIT_H, GIT_REFRESH_INTERVAL, GIT_STATUS_ROW_H, HEADER_H};

/// Resultado de uma atualização de status Git em background.
pub(super) enum GitRefresh {
    /// O diretório não pertence a nenhum repositório.
    NotRepository,
    /// Status carregado com sucesso.
    Status { root: PathBuf, status: GitStatus },
    /// Falha ao consultar o repositório.
    Failed(String),
}

/// Resultado de uma consulta de log: diretório consultado + commits.
pub(super) type LogRefresh = (PathBuf, Result<Vec<CommitInfo>, String>);
/// Resultado de uma consulta de blame: arquivo consultado + linhas.
pub(super) type BlameRefresh = (PathBuf, Result<Vec<BlameLine>, String>);
/// Resultado de uma consulta de branches: diretório consultado + branches.
pub(super) type BranchesRefresh = (PathBuf, Result<Vec<BranchInfo>, String>);
/// Resultado de uma consulta de stashes: diretório consultado + entradas.
pub(super) type StashesRefresh = (PathBuf, Result<Vec<StashInfo>, String>);

/// Mutação Git executada fora da thread de UI (issue #36).
#[derive(Clone, Debug)]
pub(super) enum GitAction {
    Stage { paths: Vec<PathBuf>, stage: bool },
    Commit(String),
    Checkout(String),
    CreateBranch(String),
    DeleteBranch(String),
    StashPush(String),
    StashPop(String),
}

/// Falha de uma mutação Git, já localizada para exibição.
pub(super) struct GitActionFailure {
    pub(super) message: String,
    pub(super) not_repo: bool,
}

/// Resultado de uma mutação Git: diretório alvo, ação e desfecho.
pub(super) type GitActionResult = (PathBuf, GitAction, Result<(), GitActionFailure>);

/// Executa `action` contra o repositório de `dir` fora da thread de UI,
/// mapeando erros via [`git_error_text`].
pub(super) fn run_git_action(dir: &Path, action: &GitAction) -> Result<(), GitActionFailure> {
    let Some(repo) = Repo::discover(dir) else {
        return Err(GitActionFailure {
            message: git_error_text(&GitError::NotARepository),
            not_repo: true,
        });
    };
    let result = match action {
        GitAction::Stage { paths, stage: true } => repo.stage(paths),
        GitAction::Stage {
            paths,
            stage: false,
        } => repo.unstage(paths),
        GitAction::Commit(message) => repo.commit(message).map(|_| ()),
        GitAction::Checkout(name) => repo.checkout(name),
        GitAction::CreateBranch(name) => repo.create_branch(name),
        GitAction::DeleteBranch(name) => repo.delete_branch(name),
        GitAction::StashPush(message) => repo.stash_push(message),
        GitAction::StashPop(id) => repo.stash_pop(id),
    };
    result.map_err(|error| GitActionFailure {
        message: git_error_text(&error),
        not_repo: false,
    })
}

/// Diálogo de criação de branch (N na aba Branches).
pub(super) struct BranchDialog {
    /// Pedir foco do campo de texto só no frame de abertura; depois disso
    /// o foco é do usuário (sem re-pedir a cada frame).
    pub(super) needs_focus: bool,
    pub(super) name: String,
    pub(super) error: Option<String>,
}

/// Diálogo de stash push (S na aba Stashes).
pub(super) struct StashDialog {
    /// Pedir foco do campo de texto só no frame de abertura; depois disso
    /// o foco é do usuário (sem re-pedir a cada frame).
    pub(super) needs_focus: bool,
    pub(super) message: String,
    pub(super) error: Option<String>,
}

/// Confirmação de uma ação destrutiva no painel Git.
#[derive(Clone, Debug)]
pub(super) enum GitConfirm {
    /// Troca de branch: altera o worktree, então pede confirmação antes.
    CheckoutBranch(String),
    DeleteBranch(String),
    PopStash(String),
}

/// Aba visível no painel Git.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum GitTab {
    #[default]
    Status,
    Log,
    Blame,
    Branches,
    Stashes,
}

impl GitTab {
    /// Próxima aba, em ciclo (usada por Shift+Tab).
    pub(super) fn next(self) -> Self {
        match self {
            Self::Status => Self::Log,
            Self::Log => Self::Blame,
            Self::Blame => Self::Branches,
            Self::Branches => Self::Stashes,
            Self::Stashes => Self::Status,
        }
    }
}

/// Estado do painel Git.
#[derive(Default)]
pub(super) struct GitState {
    /// Painel visível (Ctrl+G alterna).
    pub(super) visible: bool,
    /// Aba ativa (Status, Log ou Blame).
    pub(super) tab: GitTab,
    /// Diretório da última consulta (para detectar troca de painel).
    pub(super) requested_dir: Option<PathBuf>,
    /// Raiz do repositório descoberto.
    pub(super) root: Option<PathBuf>,
    /// Último status válido.
    pub(super) status: Option<GitStatus>,
    /// O diretório atual não é um repositório.
    pub(super) not_repo: bool,
    /// Erro da última consulta.
    pub(super) error: Option<String>,
    /// Erro da última ação (stage/unstage/commit).
    pub(super) action_error: Option<String>,
    /// Consulta em andamento.
    pub(super) receiver: Option<Receiver<(PathBuf, GitRefresh)>>,
    /// Mutação Git em andamento (no máximo uma por vez).
    pub(super) action_receiver: Option<Receiver<GitActionResult>>,
    /// Commits carregados para a aba Log.
    pub(super) log: Vec<CommitInfo>,
    /// Grafo ASCII correspondente a `log`.
    pub(super) log_graph: Vec<String>,
    /// Diretório dos dados de log atuais (ou da requisição em voo).
    pub(super) log_dir: Option<PathBuf>,
    /// Erro ao carregar o log.
    pub(super) log_error: Option<String>,
    /// Requisição de log em andamento.
    pub(super) log_receiver: Option<Receiver<LogRefresh>>,
    /// Linhas de blame carregadas.
    pub(super) blame: Vec<BlameLine>,
    /// Arquivo dos dados de blame atuais (ou da requisição em voo).
    pub(super) blame_path: Option<PathBuf>,
    /// Erro ao carregar o blame.
    pub(super) blame_error: Option<String>,
    /// Requisição de blame em andamento.
    pub(super) blame_receiver: Option<Receiver<BlameRefresh>>,
    /// O blame atingiu o limite de linhas.
    pub(super) blame_truncated: bool,
    /// Branches carregadas para a aba Branches.
    pub(super) branches: Vec<BranchInfo>,
    /// Diretório dos dados de branches atuais (ou da requisição em voo).
    pub(super) branches_dir: Option<PathBuf>,
    /// Erro ao carregar as branches.
    pub(super) branches_error: Option<String>,
    /// Requisição de branches em andamento.
    pub(super) branches_receiver: Option<Receiver<BranchesRefresh>>,
    /// Stashes carregados para a aba Stashes.
    pub(super) stashes: Vec<StashInfo>,
    /// Diretório dos dados de stashes atuais (ou da requisição em voo).
    pub(super) stashes_dir: Option<PathBuf>,
    /// Erro ao carregar os stashes.
    pub(super) stashes_error: Option<String>,
    /// Requisição de stashes em andamento.
    pub(super) stashes_receiver: Option<Receiver<StashesRefresh>>,
    /// Diálogo de criação de branch.
    pub(super) branch_dialog: Option<BranchDialog>,
    /// Diálogo de stash push.
    pub(super) stash_dialog: Option<StashDialog>,
    /// Confirmação pendente (excluir branch / aplicar stash).
    pub(super) confirm: Option<GitConfirm>,
    /// Aviso modal de uma ação do painel Git.
    pub(super) notice: Option<String>,
    /// Mensagem de commit em edição.
    pub(super) commit_message: String,
    /// Linha focada na lista (staged + modified + untracked, ou log).
    pub(super) focus: usize,
    /// O teclado está focado no painel Git.
    pub(super) focused: bool,
    /// O campo de mensagem está com foco (suspende atalhos).
    pub(super) commit_focused: bool,
    /// Início da última consulta, para o refresh periódico.
    pub(super) last_loaded: Option<Instant>,
    /// Linhas achatadas do status (recomputadas só quando o status muda).
    pub(super) status_rows: Vec<GitStatusRow>,
}

impl GitState {
    /// Substitui o status e reconstrói a lista achatada uma única vez.
    pub(super) fn set_status(&mut self, status: Option<GitStatus>) {
        self.status = status;
        self.rebuild_status_rows();
    }

    pub(super) fn rebuild_status_rows(&mut self) {
        let mut rows = Vec::new();
        if let Some(status) = self.status.as_ref() {
            let mut entry_index = 0usize;
            for (section, entries, stage) in [
                (GitSection::Staged, &status.staged, false),
                (GitSection::Modified, &status.modified, true),
                (GitSection::Untracked, &status.untracked, true),
            ] {
                if entries.is_empty() {
                    continue;
                }
                rows.push(GitStatusRow::Header {
                    section,
                    count: entries.len(),
                });
                for entry in entries {
                    rows.push(GitStatusRow::Entry {
                        index: entry_index,
                        stage,
                        path: entry.path.clone(),
                        status: entry.status,
                    });
                    entry_index += 1;
                }
            }
        }
        self.status_rows = rows;
    }
}

/// Seção de uma linha do painel Git.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GitSection {
    Staged,
    Modified,
    Untracked,
}

/// Linha achatada da aba Status: cabeçalho de seção ou entrada de arquivo.
pub(super) enum GitStatusRow {
    Header {
        section: GitSection,
        count: usize,
    },
    Entry {
        /// Índice na ordem staged + modified + untracked (navegação por teclado).
        index: usize,
        stage: bool,
        path: PathBuf,
        status: FileStatus,
    },
}

impl AranduApp {
    /// Alterna a visibilidade do painel Git.
    pub(super) fn toggle_git_panel(&mut self) {
        self.git.visible = !self.git.visible;
        self.git.focused = false;
        if self.git.visible {
            self.request_git_refresh(true);
        }
    }

    /// Diretório usado para descobrir o repositório: o do painel ativo.
    pub(super) fn git_target_dir(&self) -> PathBuf {
        self.active_panel().cwd.clone()
    }

    /// Arquivo focado no painel ativo, se for um arquivo (não diretório).
    pub(super) fn git_blame_target(&self) -> Option<PathBuf> {
        let panel = self.active_panel();
        let entry = panel.entries.get(panel.focus)?;
        (!entry.is_dir).then(|| entry.path.clone())
    }

    /// Abre o painel Git já na aba Log.
    pub(super) fn open_git_log(&mut self) {
        self.git.visible = true;
        self.git.tab = GitTab::Log;
        self.git.focus = 0;
        self.git.focused = false;
        self.request_git_refresh(true);
    }

    /// Dispara a consulta do log se a aba Log estiver ativa e os dados forem
    /// de outro diretório.
    pub(super) fn request_git_log(&mut self, force: bool) {
        if self.git.tab != GitTab::Log {
            return;
        }
        let dir = self.git_target_dir();
        if force {
            self.git.log_receiver = None;
            self.git.log_dir = None;
            self.git.log_error = None;
        }
        if self.git.log_receiver.is_some() {
            return;
        }
        if !force && self.git.log_dir.as_deref() == Some(dir.as_path()) {
            return;
        }

        // `log_dir` só é marcado quando o pump aplica o resultado; enquanto
        // a consulta está em voo, `log_receiver.is_some()` evita duplicatas
        // e um resultado descartado pode ser pedido de novo ao voltar.
        let (sender, receiver) = mpsc::channel();
        self.git.log_receiver = Some(receiver);
        std::thread::spawn(move || {
            let result = match Repo::discover(&dir) {
                None => Err(git_error_text(&GitError::NotARepository)),
                Some(repo) => repo
                    .log(DEFAULT_LOG_LIMIT)
                    .map_err(|error| git_error_text(&error)),
            };
            let _ = sender.send((dir, result));
        });
    }

    /// Dispara o blame do arquivo focado quando a aba Blame está ativa.
    pub(super) fn request_git_blame(&mut self, force: bool) {
        if self.git.tab != GitTab::Blame {
            return;
        }
        let Some(path) = self.git_blame_target() else {
            if self.git.blame_receiver.is_none() {
                self.git.blame.clear();
                self.git.blame_path = None;
                self.git.blame_error = None;
                self.git.blame_truncated = false;
            }
            return;
        };
        let dir = self.git_target_dir();
        if force {
            self.git.blame_receiver = None;
            self.git.blame_path = None;
            self.git.blame_error = None;
        }
        if self.git.blame_receiver.is_some() {
            return;
        }
        if !force && self.git.blame_path.as_deref() == Some(path.as_path()) {
            return;
        }

        // `blame_path` só é marcado na aplicação do resultado (ver log).
        let (sender, receiver) = mpsc::channel();
        self.git.blame_receiver = Some(receiver);
        std::thread::spawn(move || {
            let result = match Repo::discover(&dir) {
                None => Err(git_error_text(&GitError::NotARepository)),
                Some(repo) => repo
                    .blame_file(&path, DEFAULT_BLAME_LINES)
                    .map_err(|error| git_error_text(&error)),
            };
            let _ = sender.send((path, result));
        });
    }

    /// Dispara a consulta de branches se a aba Branches estiver ativa.
    pub(super) fn request_git_branches(&mut self, force: bool) {
        if self.git.tab != GitTab::Branches {
            return;
        }
        let dir = self.git_target_dir();
        if force {
            self.git.branches_receiver = None;
            self.git.branches_dir = None;
            self.git.branches_error = None;
        }
        if self.git.branches_receiver.is_some() {
            return;
        }
        if !force && self.git.branches_dir.as_deref() == Some(dir.as_path()) {
            return;
        }

        // `branches_dir` só é marcado na aplicação do resultado (ver log).
        let (sender, receiver) = mpsc::channel();
        self.git.branches_receiver = Some(receiver);
        std::thread::spawn(move || {
            let result = match Repo::discover(&dir) {
                None => Err(git_error_text(&GitError::NotARepository)),
                Some(repo) => repo.branches().map_err(|error| git_error_text(&error)),
            };
            let _ = sender.send((dir, result));
        });
    }

    /// Dispara a consulta de stashes se a aba Stashes estiver ativa.
    pub(super) fn request_git_stashes(&mut self, force: bool) {
        if self.git.tab != GitTab::Stashes {
            return;
        }
        let dir = self.git_target_dir();
        if force {
            self.git.stashes_receiver = None;
            self.git.stashes_dir = None;
            self.git.stashes_error = None;
        }
        if self.git.stashes_receiver.is_some() {
            return;
        }
        if !force && self.git.stashes_dir.as_deref() == Some(dir.as_path()) {
            return;
        }

        // `stashes_dir` só é marcado na aplicação do resultado (ver log).
        let (sender, receiver) = mpsc::channel();
        self.git.stashes_receiver = Some(receiver);
        std::thread::spawn(move || {
            let result = match Repo::discover(&dir) {
                None => Err(git_error_text(&GitError::NotARepository)),
                Some(repo) => repo.stashes().map_err(|error| git_error_text(&error)),
            };
            let _ = sender.send((dir, result));
        });
    }

    /// Dispara (se necessário) uma consulta de status em background.
    ///
    /// `force` ignora o intervalo de 10 s e reinicia uma consulta em voo —
    /// usado após abrir o painel e depois de stage/unstage/commit.
    pub(super) fn request_git_refresh(&mut self, force: bool) {
        if !self.git.visible {
            return;
        }
        self.request_git_log(force);
        self.request_git_blame(force);
        self.request_git_branches(force);
        self.request_git_stashes(force);
        let dir = self.git_target_dir();
        if force {
            // A thread antiga termina sozinha; o `send` falha no canal órfão.
            self.git.receiver = None;
        } else if self.git.receiver.is_some() {
            return;
        }

        let dir_changed = self.git.requested_dir.as_deref() != Some(dir.as_path());
        let due = self
            .git
            .last_loaded
            .is_none_or(|loaded| loaded.elapsed() >= GIT_REFRESH_INTERVAL);
        if !force && !dir_changed && !due {
            return;
        }

        // `requested_dir`/`last_loaded` só são marcados quando o pump aplica
        // o resultado; em voo, `receiver.is_some()` evita duplicatas e um
        // resultado descartado pode ser pedido de novo ao voltar ao diretório.
        let (sender, receiver) = mpsc::channel();
        self.git.receiver = Some(receiver);
        std::thread::spawn(move || {
            let refresh = match Repo::discover(&dir) {
                None => GitRefresh::NotRepository,
                Some(repo) => match repo.status() {
                    Ok(status) => GitRefresh::Status {
                        root: repo.root().to_path_buf(),
                        status,
                    },
                    Err(error) => GitRefresh::Failed(error.to_string()),
                },
            };
            let _ = sender.send((dir, refresh));
        });
    }

    /// Drena o resultado da consulta de status sem bloquear a UI.
    pub(super) fn pump_git(&mut self) {
        self.pump_git_action();
        self.pump_git_log();
        self.pump_git_blame();
        self.pump_git_branches();
        self.pump_git_stashes();
        let Some(receiver) = self.git.receiver.as_ref() else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.git.receiver = None;
                return;
            }
        };
        self.git.receiver = None;
        let (dir, refresh) = result;
        // Descarta resultados de um diretório que não é mais o alvo.
        if self.git_target_dir() != dir {
            return;
        }
        self.git.requested_dir = Some(dir.clone());
        self.git.last_loaded = Some(Instant::now());
        match refresh {
            GitRefresh::NotRepository => {
                self.git.root = None;
                self.git.set_status(None);
                self.git.not_repo = true;
                self.git.error = None;
                self.git.action_error = None;
            }
            GitRefresh::Status { root, status } => {
                let rows = status.staged.len() + status.modified.len() + status.untracked.len();
                self.git.root = Some(root);
                self.git.set_status(Some(status));
                self.git.not_repo = false;
                self.git.error = None;
                self.git.focus = self.git.focus.min(rows.saturating_sub(1));
            }
            GitRefresh::Failed(error) => {
                self.git.error = Some(error);
                self.git.not_repo = false;
            }
        }
    }

    /// Drena o resultado do log em background.
    pub(super) fn pump_git_log(&mut self) {
        let Some(receiver) = self.git.log_receiver.as_ref() else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.git.log_receiver = None;
                return;
            }
        };
        self.git.log_receiver = None;
        let (dir, result) = result;
        if self.git_target_dir() != dir {
            return;
        }
        self.git.log_dir = Some(dir);
        match result {
            Ok(commits) => {
                self.git.log_graph = render_graph(&commits);
                self.git.log = commits;
                self.git.log_error = None;
                self.git.focus = self.git.focus.min(self.git.log.len().saturating_sub(1));
            }
            Err(error) => {
                self.git.log.clear();
                self.git.log_graph.clear();
                self.git.log_error = Some(error);
            }
        }
    }

    /// Drena o resultado do blame em background.
    pub(super) fn pump_git_blame(&mut self) {
        let Some(receiver) = self.git.blame_receiver.as_ref() else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.git.blame_receiver = None;
                return;
            }
        };
        self.git.blame_receiver = None;
        let (path, result) = result;
        // Descarta resultados de um arquivo que já não está focado.
        if self.git_blame_target().as_deref() != Some(path.as_path()) {
            return;
        }
        self.git.blame_path = Some(path);
        match result {
            Ok(lines) => {
                self.git.blame_truncated = lines.len() >= DEFAULT_BLAME_LINES;
                self.git.blame = lines;
                self.git.blame_error = None;
            }
            Err(error) => {
                self.git.blame.clear();
                self.git.blame_truncated = false;
                self.git.blame_error = Some(error);
            }
        }
    }

    /// Drena o resultado da consulta de branches em background.
    pub(super) fn pump_git_branches(&mut self) {
        let Some(receiver) = self.git.branches_receiver.as_ref() else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.git.branches_receiver = None;
                return;
            }
        };
        self.git.branches_receiver = None;
        let (dir, result) = result;
        if self.git_target_dir() != dir {
            return;
        }
        self.git.branches_dir = Some(dir);
        match result {
            Ok(branches) => {
                self.git.focus = self.git.focus.min(branches.len().saturating_sub(1));
                self.git.branches = branches;
                self.git.branches_error = None;
            }
            Err(error) => {
                self.git.branches.clear();
                self.git.branches_error = Some(error);
            }
        }
    }

    /// Drena o resultado da consulta de stashes em background.
    pub(super) fn pump_git_stashes(&mut self) {
        let Some(receiver) = self.git.stashes_receiver.as_ref() else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.git.stashes_receiver = None;
                return;
            }
        };
        self.git.stashes_receiver = None;
        let (dir, result) = result;
        if self.git_target_dir() != dir {
            return;
        }
        self.git.stashes_dir = Some(dir);
        match result {
            Ok(stashes) => {
                self.git.focus = self.git.focus.min(stashes.len().saturating_sub(1));
                self.git.stashes = stashes;
                self.git.stashes_error = None;
            }
            Err(error) => {
                self.git.stashes.clear();
                self.git.stashes_error = Some(error);
            }
        }
    }

    /// Linhas do painel Git na ordem exibida: `(staged?, caminho absoluto)`.
    pub(super) fn git_rows(&self) -> Vec<(bool, PathBuf)> {
        let (Some(status), Some(root)) = (&self.git.status, &self.git.root) else {
            return Vec::new();
        };
        status
            .staged
            .iter()
            .map(|entry| (true, root.join(&entry.path)))
            .chain(
                status
                    .modified
                    .iter()
                    .map(|entry| (false, root.join(&entry.path))),
            )
            .chain(
                status
                    .untracked
                    .iter()
                    .map(|entry| (false, root.join(&entry.path))),
            )
            .collect()
    }

    /// Dispara uma mutação Git em background. No máximo uma em voo: novas
    /// tentativas são ignoradas enquanto houver uma pendente. Retorna
    /// `true` se o trabalho foi enfileirado.
    pub(super) fn spawn_git_action(&mut self, action: GitAction) -> bool {
        if self.git.action_receiver.is_some() {
            return false;
        }
        let dir = self.git_target_dir();
        let (sender, receiver) = mpsc::channel();
        self.git.action_receiver = Some(receiver);
        std::thread::spawn(move || {
            let result = run_git_action(&dir, &action);
            let _ = sender.send((dir, action, result));
        });
        true
    }

    /// Drena o resultado da mutação Git em background e aplica o desfecho:
    /// sucesso recarrega o diretório atual; erro vira `action_error` (status/
    /// commit) ou aviso modal/diálogo, conforme a ação. Se o diretório alvo
    /// mudou enquanto a mutação rodava, o resultado ainda é reportado, mas
    /// o refresh olha o diretório atual (leituras descartam o obsoleto).
    pub(super) fn pump_git_action(&mut self) {
        let Some(receiver) = self.git.action_receiver.as_ref() else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.git.action_receiver = None;
                return;
            }
        };
        self.git.action_receiver = None;
        let (dir, action, outcome) = result;
        let dir_unchanged = self.git_target_dir() == dir;
        match outcome {
            Ok(()) => match &action {
                GitAction::Stage { .. } => self.git.action_error = None,
                GitAction::Commit(message) => {
                    self.git.action_error = None;
                    if dir_unchanged && self.git.commit_message.trim() == message {
                        self.git.commit_message.clear();
                    }
                }
                GitAction::CreateBranch(_) => self.git.branch_dialog = None,
                GitAction::Checkout(_) | GitAction::StashPush(_) | GitAction::StashPop(_) => {
                    self.git.notice = None;
                    self.reload_dir(&dir);
                }
                GitAction::DeleteBranch(_) => {}
            },
            Err(failure) => {
                if failure.not_repo && dir_unchanged {
                    self.git.not_repo = true;
                    self.git.set_status(None);
                }
                match &action {
                    GitAction::Stage { .. } | GitAction::Commit(_) => {
                        self.git.action_error = Some(failure.message);
                    }
                    GitAction::CreateBranch(_) => {
                        if let Some(dialog) = self.git.branch_dialog.as_mut() {
                            dialog.error = Some(failure.message);
                        } else {
                            self.git.notice = Some(failure.message);
                        }
                    }
                    _ => self.git.notice = Some(failure.message),
                }
            }
        }
        self.request_git_refresh(true);
    }

    /// Executa stage (`stage = true`) ou unstage de um caminho e atualiza.
    pub(super) fn git_toggle(&mut self, path: PathBuf, stage: bool) {
        self.spawn_git_action(GitAction::Stage {
            paths: vec![path],
            stage,
        });
    }

    /// Cria um commit com a mensagem digitada e o index atual.
    pub(super) fn git_commit(&mut self) {
        let message = self.git.commit_message.trim().to_owned();
        if message.is_empty() {
            return;
        }
        self.spawn_git_action(GitAction::Commit(message));
    }

    /// Faz checkout da branch selecionada e recarrega o painel.
    pub(super) fn git_checkout(&mut self, name: &str) {
        self.spawn_git_action(GitAction::Checkout(name.to_owned()));
    }

    /// Cria uma branch no HEAD atual. O diálogo fica aberto até o resultado
    /// assíncrono: sucesso o fecha (via `pump_git_action`), erro vai para
    /// `dialog.error`. Retorna `true` se o trabalho foi enfileirado.
    pub(super) fn git_create_branch(&mut self, name: &str) -> bool {
        self.spawn_git_action(GitAction::CreateBranch(name.to_owned()))
    }

    /// Exclui uma branch e recarrega a lista. Retorna `true` se enfileirado.
    pub(super) fn git_delete_branch(&mut self, name: &str) -> bool {
        self.spawn_git_action(GitAction::DeleteBranch(name.to_owned()))
    }

    /// Guarda as mudanças atuais num stash.
    pub(super) fn git_stash_push(&mut self, message: &str) {
        self.spawn_git_action(GitAction::StashPush(message.to_owned()));
    }

    /// Reaplica o stash indicado e o remove da pilha.
    pub(super) fn git_stash_pop(&mut self, id: &str) {
        self.spawn_git_action(GitAction::StashPop(id.to_owned()));
    }

    /// Desenha o painel Git completo (cabeçalho, listas e formulário).
    pub(super) fn draw_git_panel(&mut self, ui: &mut Ui, rect: Rect, visuals: &egui::Visuals) {
        ui.painter().rect_filled(rect, 0.0, visuals.faint_bg_color);

        let inner = Rect::from_min_max(
            pos2(rect.left() + 8.0, rect.top()),
            pos2(rect.right() - 8.0, rect.bottom()),
        );
        let toggle_hint = self
            .keymap
            .effective(Action::ToggleGitPanel)
            .into_iter()
            .next()
            .map(|binding| format!("{binding} {}", action_description(Action::ToggleGitPanel)));
        let branch_info = self.git.status.as_ref().map(|status| {
            let branch = status
                .branch
                .clone()
                .unwrap_or_else(|| rust_i18n::t!("git_detached").into_owned());
            let upstream = status
                .upstream
                .as_ref()
                .map(|upstream| format!("{upstream} ↑{} ↓{}", status.ahead, status.behind));
            (branch, upstream)
        });
        let mut next_tab: Option<GitTab> = None;

        ui.scope_builder(UiBuilder::new().max_rect(inner), |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let header = ui.allocate_ui_with_layout(
                vec2(ui.available_width(), HEADER_H),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.label(RichText::new(rust_i18n::t!("git_title")).strong());
                    let tabs = [
                        (GitTab::Status, rust_i18n::t!("git_tab_status").into_owned()),
                        (GitTab::Log, rust_i18n::t!("git_tab_log").into_owned()),
                        (GitTab::Blame, rust_i18n::t!("git_tab_blame").into_owned()),
                        (
                            GitTab::Branches,
                            rust_i18n::t!("git_tab_branches").into_owned(),
                        ),
                        (
                            GitTab::Stashes,
                            rust_i18n::t!("git_tab_stashes").into_owned(),
                        ),
                    ];
                    for (tab, label) in tabs {
                        let response = ui
                            .selectable_label(self.git.tab == tab, RichText::new(label).size(11.5));
                        if response.clicked() {
                            next_tab = Some(tab);
                        }
                    }
                    if let Some((branch, upstream)) = &branch_info {
                        ui.label(
                            RichText::new(branch)
                                .size(12.0)
                                .color(visuals.weak_text_color()),
                        );
                        if let Some(upstream) = upstream {
                            ui.label(
                                RichText::new(upstream)
                                    .size(11.0)
                                    .color(visuals.weak_text_color()),
                            );
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if let Some(hint) = &toggle_hint {
                            ui.label(
                                RichText::new(hint)
                                    .size(12.0)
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
            self.draw_git_body(ui, body, visuals);
        });

        if let Some(tab) = next_tab {
            self.git.tab = tab;
            self.git.focus = 0;
        }

        ui.painter().vline(
            rect.left(),
            rect.y_range(),
            visuals.widgets.noninteractive.bg_stroke,
        );
    }

    pub(super) fn draw_git_body(&mut self, ui: &mut Ui, body: Rect, visuals: &egui::Visuals) {
        let background = ui.interact(body, ui.scope_id().with("git-panel-bg"), Sense::click());
        if background.clicked() {
            self.git.focused = true;
        }

        if self.git.not_repo && self.git.status.is_none() {
            draw_preview_centered(ui, body, rust_i18n::t!("git_not_repository"), visuals);
            return;
        }
        if let Some(error) = self.git.error.clone() {
            draw_preview_centered(ui, body, error, visuals);
            return;
        }

        match self.git.tab {
            GitTab::Status => self.draw_git_status_body(ui, body, visuals),
            GitTab::Log => self.draw_git_log_body(ui, body, visuals),
            GitTab::Blame => self.draw_git_blame_body(ui, body, visuals),
            GitTab::Branches => self.draw_git_branches_body(ui, body, visuals),
            GitTab::Stashes => self.draw_git_stashes_body(ui, body, visuals),
        }
    }

    /// Aba Status: seções Staged/Modified/Untracked e formulário de commit.
    ///
    /// As linhas são achatadas uma única vez (quando o status muda) e
    /// renderizadas com `show_rows`, então só as visíveis viram widgets.
    pub(super) fn draw_git_status_body(
        &mut self,
        ui: &mut Ui,
        body: Rect,
        visuals: &egui::Visuals,
    ) {
        let has_staged = self
            .git
            .status
            .as_ref()
            .is_some_and(|status| !status.staged.is_empty());
        let Some(root) = self.git.root.clone() else {
            draw_preview_centered(ui, body, rust_i18n::t!("git_loading"), visuals);
            return;
        };
        if self.git.status.is_none() {
            draw_preview_centered(ui, body, rust_i18n::t!("git_loading"), visuals);
            return;
        }

        let footer_h = GIT_COMMIT_H.min(body.height() * 0.5);
        let list_rect = Rect::from_min_max(
            body.min,
            pos2(
                body.right(),
                (body.bottom() - footer_h).max(body.top() + 1.0),
            ),
        );
        let footer_rect = Rect::from_min_max(pos2(body.left(), list_rect.bottom()), body.max);

        let focus = self.git.focus;
        let focused_panel = self.git.focused;
        let mut clicked: Option<(usize, bool, PathBuf)> = None;
        let mut commit_clicked = false;

        let rows = std::mem::take(&mut self.git.status_rows);
        ui.scope_builder(
            UiBuilder::new().max_rect(list_rect.shrink2(vec2(6.0, 4.0))),
            |ui| {
                if rows.is_empty() {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(rust_i18n::t!("git_clean")).color(visuals.weak_text_color()),
                    );
                    return;
                }
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show_rows(ui, GIT_STATUS_ROW_H, rows.len(), |ui, range| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for row in &rows[range] {
                            match row {
                                GitStatusRow::Header { section, count } => {
                                    let title = match section {
                                        GitSection::Staged => rust_i18n::t!("git_staged"),
                                        GitSection::Modified => rust_i18n::t!("git_modified"),
                                        GitSection::Untracked => rust_i18n::t!("git_untracked"),
                                    };
                                    ui.label(
                                        RichText::new(format!("{title} ({count})"))
                                            .small()
                                            .strong()
                                            .color(visuals.weak_text_color()),
                                    );
                                }
                                GitStatusRow::Entry {
                                    index,
                                    stage,
                                    path,
                                    status,
                                } => {
                                    let focused = focused_panel && *index == focus;
                                    let text =
                                        format!("{}  {}", status_glyph(*status), path.display());
                                    let mut rich = RichText::new(text).size(13.0);
                                    if focused {
                                        rich = rich.strong().color(visuals.strong_text_color());
                                    }
                                    let response = ui
                                        .add(Label::new(rich).sense(Sense::click()))
                                        .on_hover_text(path.display().to_string());
                                    if response.clicked() {
                                        clicked = Some((*index, *stage, root.join(path)));
                                    }
                                }
                            }
                        }
                    });
            },
        );
        self.git.status_rows = rows;

        ui.scope_builder(
            UiBuilder::new().max_rect(footer_rect.shrink2(vec2(6.0, 2.0))),
            |ui| {
                ui.separator();
                let editor = egui::TextEdit::multiline(&mut self.git.commit_message)
                    .hint_text(rust_i18n::t!("git_commit_placeholder"))
                    .desired_rows(2)
                    .desired_width(f32::INFINITY);
                let response = ui.add(editor);
                self.git.commit_focused = response.has_focus();

                let enabled = has_staged
                    && !self.git.commit_message.trim().is_empty()
                    && self.git.action_receiver.is_none();
                let button =
                    ui.add_enabled(enabled, egui::Button::new(rust_i18n::t!("git_commit")));
                if button.clicked() {
                    commit_clicked = true;
                }
                if let Some(error) = &self.git.action_error {
                    ui.label(
                        RichText::new(error)
                            .small()
                            .color(ui.visuals().error_fg_color),
                    );
                }
            },
        );

        if let Some((index, stage, path)) = clicked {
            self.git.focus = index;
            self.git.focused = true;
            self.git_toggle(path, stage);
        }
        if commit_clicked {
            self.git_commit();
        }
    }

    /// Aba Log: lista virtualizada de commits com grafo ASCII.
    pub(super) fn draw_git_log_body(&mut self, ui: &mut Ui, body: Rect, visuals: &egui::Visuals) {
        if let Some(error) = self.git.log_error.clone() {
            draw_preview_centered(ui, body, error, visuals);
            return;
        }
        if self.git.log.is_empty() {
            let message = if self.git.log_receiver.is_some() {
                rust_i18n::t!("git_loading")
            } else {
                rust_i18n::t!("git_log_empty")
            };
            draw_preview_centered(ui, body, message, visuals);
            return;
        }

        const LOG_ROW_H: f32 = 20.0;
        let rows = self.git.log.len();
        let focus = self.git.focus;
        let focused_panel = self.git.focused;
        let mut clicked = None;

        ui.scope_builder(
            UiBuilder::new().max_rect(body.shrink2(vec2(6.0, 4.0))),
            |ui| {
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show_rows(ui, LOG_ROW_H, rows, |ui, range| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for index in range {
                            let commit = &self.git.log[index];
                            let graph = self
                                .git
                                .log_graph
                                .get(index)
                                .map(String::as_str)
                                .unwrap_or("");
                            let text = format!(
                                "{graph:<6} {} {:<44} {:<12} {}",
                                commit.id, commit.message, commit.author, commit.time
                            );
                            let mut rich = RichText::new(text).monospace().size(11.5);
                            if focused_panel && index == focus {
                                rich = rich.strong().color(visuals.strong_text_color());
                            }
                            let response =
                                ui.add(Label::new(rich).truncate().sense(Sense::click()));
                            if response.clicked() {
                                clicked = Some(index);
                            }
                        }
                    });
            },
        );

        if let Some(index) = clicked {
            self.git.focus = index;
            self.git.focused = true;
        }
    }

    /// Aba Branches: branches locais, com a atual marcada.
    pub(super) fn draw_git_branches_body(
        &mut self,
        ui: &mut Ui,
        body: Rect,
        visuals: &egui::Visuals,
    ) {
        if let Some(error) = self.git.branches_error.clone() {
            draw_preview_centered(ui, body, error, visuals);
            return;
        }
        if self.git.branches.is_empty() {
            let message = if self.git.branches_receiver.is_some() {
                rust_i18n::t!("git_loading")
            } else {
                rust_i18n::t!("git_branches_empty")
            };
            draw_preview_centered(ui, body, message, visuals);
            return;
        }

        const BRANCH_ROW_H: f32 = 20.0;
        let rows = self.git.branches.len();
        let focus = self.git.focus;
        let focused_panel = self.git.focused;
        let mut clicked = None;

        ui.scope_builder(
            UiBuilder::new().max_rect(body.shrink2(vec2(6.0, 4.0))),
            |ui| {
                ui.label(
                    RichText::new(rust_i18n::t!("git_branches_hint"))
                        .small()
                        .color(visuals.weak_text_color()),
                );
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show_rows(ui, BRANCH_ROW_H, rows, |ui, range| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for index in range {
                            let branch = &self.git.branches[index];
                            let marker = if branch.current { "●" } else { " " };
                            let text = format!("{marker} {:<28} {}", branch.name, branch.commit);
                            let mut rich = RichText::new(text).monospace().size(11.5);
                            if focused_panel && index == focus {
                                rich = rich.strong().color(visuals.strong_text_color());
                            }
                            let response =
                                ui.add(Label::new(rich).truncate().sense(Sense::click()));
                            if response.clicked() {
                                clicked = Some(index);
                            }
                        }
                    });
            },
        );

        if let Some(index) = clicked {
            self.git.focus = index;
            self.git.focused = true;
        }
    }

    /// Aba Stashes: pilha de stashes, do mais recente para o mais antigo.
    pub(super) fn draw_git_stashes_body(
        &mut self,
        ui: &mut Ui,
        body: Rect,
        visuals: &egui::Visuals,
    ) {
        if let Some(error) = self.git.stashes_error.clone() {
            draw_preview_centered(ui, body, error, visuals);
            return;
        }
        if self.git.stashes.is_empty() {
            let message = if self.git.stashes_receiver.is_some() {
                rust_i18n::t!("git_loading")
            } else {
                rust_i18n::t!("git_stashes_empty")
            };
            draw_preview_centered(ui, body, message, visuals);
            return;
        }

        const STASH_ROW_H: f32 = 20.0;
        let rows = self.git.stashes.len();
        let focus = self.git.focus;
        let focused_panel = self.git.focused;
        let mut clicked = None;

        ui.scope_builder(
            UiBuilder::new().max_rect(body.shrink2(vec2(6.0, 4.0))),
            |ui| {
                ui.label(
                    RichText::new(rust_i18n::t!("git_stashes_hint"))
                        .small()
                        .color(visuals.weak_text_color()),
                );
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show_rows(ui, STASH_ROW_H, rows, |ui, range| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for index in range {
                            let stash = &self.git.stashes[index];
                            let text = format!("{} {:<40} {}", stash.id, stash.message, stash.time);
                            let mut rich = RichText::new(text).monospace().size(11.5);
                            if focused_panel && index == focus {
                                rich = rich.strong().color(visuals.strong_text_color());
                            }
                            let response =
                                ui.add(Label::new(rich).truncate().sense(Sense::click()));
                            if response.clicked() {
                                clicked = Some(index);
                            }
                        }
                    });
            },
        );

        if let Some(index) = clicked {
            self.git.focus = index;
            self.git.focused = true;
        }
    }

    /// Aba Blame: metadados por linha + conteúdo do arquivo focado.
    pub(super) fn draw_git_blame_body(&mut self, ui: &mut Ui, body: Rect, visuals: &egui::Visuals) {
        if self.git_blame_target().is_none() {
            draw_preview_centered(ui, body, rust_i18n::t!("git_blame_need_file"), visuals);
            return;
        }
        if let Some(error) = self.git.blame_error.clone() {
            draw_preview_centered(ui, body, error, visuals);
            return;
        }
        if self.git.blame.is_empty() {
            let message = if self.git.blame_receiver.is_some() {
                rust_i18n::t!("git_loading")
            } else {
                rust_i18n::t!("git_blame_empty")
            };
            draw_preview_centered(ui, body, message, visuals);
            return;
        }

        const BLAME_ROW_H: f32 = 20.0;
        let rows = self.git.blame.len();
        let truncated = self.git.blame_truncated;

        ui.scope_builder(
            UiBuilder::new().max_rect(body.shrink2(vec2(6.0, 4.0))),
            |ui| {
                if truncated {
                    ui.label(
                        RichText::new(rust_i18n::t!(
                            "git_blame_truncated",
                            max = DEFAULT_BLAME_LINES
                        ))
                        .small()
                        .color(visuals.weak_text_color()),
                    );
                }
                let meta_width = (ui.available_width() * 0.55).clamp(120.0, 280.0);
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show_rows(ui, BLAME_ROW_H, rows, |ui, range| {
                        ui.spacing_mut().item_spacing = vec2(4.0, 0.0);
                        for index in range {
                            let line = &self.git.blame[index];
                            let author: String = line.author.chars().take(10).collect();
                            let meta = format!("{} {:<10} {}", line.commit, author, line.time);
                            ui.horizontal(|ui| {
                                ui.add_sized(
                                    [meta_width, BLAME_ROW_H - 2.0],
                                    Label::new(
                                        RichText::new(meta)
                                            .monospace()
                                            .size(11.0)
                                            .color(visuals.weak_text_color()),
                                    )
                                    .truncate(),
                                );
                                ui.add(
                                    Label::new(RichText::new(&line.content).monospace().size(11.5))
                                        .truncate(),
                                );
                            });
                        }
                    });
            },
        );
    }
}
