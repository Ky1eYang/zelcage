//! Bounded FIFO blocking pool of reusable `term_render::RenderEngine`s.
//!
//! Keeps font loading O(1) across screenshot calls while enforcing
//! `AGENTS.md` §3.2 (CPU-bound rendering on `spawn_blocking` behind a fair
//! FIFO `Semaphore`).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use term_render::{ImageFormat, RenderEngine, RenderError, RenderedScreenshot};
use tokio::sync::Semaphore;

const RENDER_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub struct RenderPool {
    permits: Arc<Semaphore>,
    engines: Arc<Mutex<Vec<RenderEngine>>>,
}

#[derive(Debug, thiserror::Error)]
pub enum RenderPoolError {
    #[error("render pool timed out waiting for worker")]
    Timeout,
    #[error("render pool closed")]
    Closed,
    #[error("render task failed: {0}")]
    Join(String),
    #[error(transparent)]
    Render(#[from] RenderError),
}

struct EngineGuard {
    pool: Arc<Mutex<Vec<RenderEngine>>>,
    engine: Option<RenderEngine>,
}

impl Drop for EngineGuard {
    fn drop(&mut self) {
        if let Some(eng) = self.engine.take()
            && let Ok(mut guard) = self.pool.lock()
        {
            guard.push(eng);
        }
    }
}

impl RenderPool {
    pub fn new(concurrency: usize) -> Self {
        let cap = concurrency.max(1);
        Self {
            permits: Arc::new(Semaphore::new(cap)),
            engines: Arc::new(Mutex::new(Vec::with_capacity(cap))),
        }
    }

    pub fn default_pool() -> Self {
        let cpus = std::thread::available_parallelism().map_or(2, std::num::NonZeroUsize::get);
        Self::new(cpus.min(4))
    }

    /// Renders `ansi` on a blocking thread with FIFO fairness.
    pub async fn render(
        &self,
        ansi: Vec<u8>,
        cols: u16,
        rows: u16,
        format: ImageFormat,
        dark: bool,
        include_text_preview: bool,
    ) -> Result<RenderedScreenshot, RenderPoolError> {
        let _permit = tokio::time::timeout(RENDER_ACQUIRE_TIMEOUT, self.permits.acquire())
            .await
            .map_err(|_| RenderPoolError::Timeout)?
            .map_err(|_| RenderPoolError::Closed)?;

        let engines = Arc::clone(&self.engines);
        let engine = engines.lock().ok().and_then(|mut v| v.pop());

        tokio::task::spawn_blocking(move || {
            let mut guard = EngineGuard {
                pool: engines,
                engine: Some(engine.unwrap_or_default()),
            };
            let eng = guard
                .engine
                .as_mut()
                .ok_or_else(|| RenderPoolError::Join("missing engine".into()))?;
            eng.render_screen(&ansi, cols, rows, format, dark, include_text_preview)
                .map_err(RenderPoolError::from)
        })
        .await
        .map_err(|e| RenderPoolError::Join(e.to_string()))?
    }
}
