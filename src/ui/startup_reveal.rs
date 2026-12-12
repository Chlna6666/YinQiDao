//! Observes the first main-window presentation without adding a visual layer.

use std::time::{Duration, Instant};

use gpui::{Context, WeakEntity, Window};

use super::MusicApp;

const MAX_CONTENT_WAIT: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(crate) enum StartupReveal {
    Pending(Instant),
    #[default]
    Done,
}

impl StartupReveal {
    pub(crate) fn pending(process_started: Instant) -> Self {
        Self::Pending(process_started)
    }
}

fn await_window_content(view: WeakEntity<MusicApp>, window: &Window, started: Instant) {
    window.on_next_frame(move |window, _| {
        if window.is_content_ready() {
            tracing::info!(
                elapsed_ms = started.elapsed().as_millis() as u64,
                "音栖岛主窗口内容就绪"
            );
        } else if started.elapsed() < MAX_CONTENT_WAIT && view.upgrade().is_some() {
            await_window_content(view, window, started);
        }
    });
}

pub(super) fn observe(app: &mut MusicApp, window: &Window, cx: &mut Context<MusicApp>) {
    if let StartupReveal::Pending(started) = std::mem::take(&mut app.startup_reveal) {
        await_window_content(cx.entity().downgrade(), window, started);
    }
}
