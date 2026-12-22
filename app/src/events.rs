//! Wake eframe on arrival instead of waiting for a preview or the idle repaint timer.
use std::sync::mpsc::{self, Receiver, SendError, Sender};

pub(crate) struct UiSender<T> {
    tx: Sender<T>,
    ctx: egui::Context,
}

impl<T> Clone for UiSender<T> {
    fn clone(&self) -> Self {
        Self {
            tx: self.tx.clone(),
            ctx: self.ctx.clone(),
        }
    }
}

impl<T> UiSender<T> {
    pub(crate) fn channel(ctx: &egui::Context) -> (Self, Receiver<T>) {
        let (tx, rx) = mpsc::channel();
        (
            Self {
                tx,
                ctx: ctx.clone(),
            },
            rx,
        )
    }
    pub(crate) fn send(&self, value: T) -> Result<(), SendError<T>> {
        self.tx.send(value)?;
        self.ctx.request_repaint();
        Ok(())
    }
}
