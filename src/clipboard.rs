use std::{sync::mpsc, thread};

use anyhow::{Context, Result};

pub struct CopyResult {
    pub label: String,
    pub result: Result<()>,
}

pub struct ClipboardWorker {
    sender: mpsc::Sender<(String, String)>,
    pub results: mpsc::Receiver<CopyResult>,
}

impl ClipboardWorker {
    pub fn start() -> Self {
        let (sender, requests) = mpsc::channel::<(String, String)>();
        let (replies, results) = mpsc::channel();
        thread::spawn(move || {
            // Keep ownership alive for selection-based clipboards such as X11.
            let mut clipboard = None;
            while let Ok((label, text)) = requests.recv() {
                let result = (|| -> Result<()> {
                    if clipboard.is_none() {
                        clipboard =
                            Some(arboard::Clipboard::new().context("Opening system clipboard")?);
                    }
                    clipboard
                        .as_mut()
                        .context("Clipboard is not initialized")?
                        .set_text(text)
                        .context("Writing system clipboard")
                })();
                if replies.send(CopyResult { label, result }).is_err() {
                    break;
                }
            }
        });
        Self { sender, results }
    }

    pub fn copy(&self, label: String, text: String) -> Result<()> {
        self.sender
            .send((label, text))
            .context("Clipboard worker disconnected")
    }
}
