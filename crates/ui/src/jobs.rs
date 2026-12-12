//! Runner genérico de jobs em background (thread + canal `mpsc`).
//!
//! Substitui os triples manuais `thread::spawn` + canal + pump espalhados
//! pela UI (preview, painéis, Git, checksums, batch rename, arquivos,
//! índice, plugins). Cada sítio guarda um `Job<T>` no lugar do
//! `Option<Receiver<T>>` manual:
//!
//! - [`Job::spawn`] para threads que devolvem um único valor;
//! - [`Job::spawn_streaming`] para threads que emitem progresso/parciais
//!   (e para as que podem desistir sem enviar nada, ex.: canceladas);
//! - [`Job::poll`] para consumir um resultado quando fica pronto;
//! - [`Job::poll_all`] para drenar resultados parciais (checksums, índice).
//!
//! Semântica de substituição: `spawn`/`spawn_streaming` descartam o
//! receptor anterior; a thread órfã termina sozinha quando o envio falha
//! (canal fechado) — mesmo comportamento dos triples manuais em
//! force-refresh. Limpeza de/recuo de gerações continua nos chamadores
//! (preview/painéis descartam resultados obsoletos no pump).

use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

/// Um job em background com receptor único.
pub(super) struct Job<T> {
    receiver: Option<Receiver<T>>,
}

impl<T> Default for Job<T> {
    fn default() -> Self {
        Self { receiver: None }
    }
}

impl<T> Job<T> {
    /// Job já iniciado a partir de um receptor existente (testes que
    /// injetam respostas manualmente pelo canal).
    pub(super) fn with_receiver(receiver: Receiver<T>) -> Self {
        Self {
            receiver: Some(receiver),
        }
    }

    /// Se há um job em voo (spawn feito e resultado ainda não consumido).
    pub(super) fn is_running(&self) -> bool {
        self.receiver.is_some()
    }

    /// Inicia `work` numa thread e guarda o canal do resultado, substituindo
    /// qualquer job anterior.
    pub(super) fn spawn(&mut self, work: impl FnOnce() -> T + Send + 'static)
    where
        T: Send + 'static,
    {
        *self = Self::spawned(work);
    }

    /// Como [`Job::spawn`], devolvendo o `Job` pronto (para literais de struct).
    pub(super) fn spawned(work: impl FnOnce() -> T + Send + 'static) -> Self
    where
        T: Send + 'static,
    {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(work());
        });
        Self {
            receiver: Some(receiver),
        }
    }

    /// Inicia uma thread que emite valores pelo `Sender` recebido
    /// (progresso, resultados parciais, ou nada se desistir cedo).
    pub(super) fn spawn_streaming(&mut self, work: impl FnOnce(Sender<T>) + Send + 'static)
    where
        T: Send + 'static,
    {
        *self = Self::spawned_streaming(work);
    }

    /// Como [`Job::spawn_streaming`], devolvendo o `Job` pronto.
    pub(super) fn spawned_streaming(work: impl FnOnce(Sender<T>) + Send + 'static) -> Self
    where
        T: Send + 'static,
    {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || work(sender));
        Self {
            receiver: Some(receiver),
        }
    }

    /// Consome um resultado, se disponível agora. Limpa o estado ao receber
    /// o valor ou ao detectar desconexão (thread terminou/panicou).
    pub(super) fn poll(&mut self) -> Option<T> {
        let receiver = self.receiver.as_ref()?;
        match receiver.try_recv() {
            Ok(value) => {
                self.receiver = None;
                Some(value)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.receiver = None;
                None
            }
        }
    }

    /// Drena todos os resultados disponíveis neste instante (streaming).
    /// Mantém o job em voo enquanto a thread estiver viva; limpa ao desconectar.
    pub(super) fn poll_all(&mut self) -> Vec<T> {
        let Some(receiver) = self.receiver.as_ref() else {
            return Vec::new();
        };
        let items: Vec<T> = receiver.try_iter().collect();
        if matches!(receiver.try_recv(), Err(TryRecvError::Disconnected)) {
            self.receiver = None;
        }
        items
    }

    /// Descarta o job em voo sem consumir o resultado (a thread órfã
    /// termina sozinha quando tentar enviar).
    pub(super) fn clear(&mut self) {
        self.receiver = None;
    }
}
