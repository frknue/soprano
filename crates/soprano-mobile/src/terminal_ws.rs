//! Interactive PTY terminal session streamed over WebSocket for mobile clients.

use std::io::{Read as _, Write as _};
use std::path::PathBuf;

use axum::extract::ws::{Message, WebSocket};
use futures::{SinkExt as _, StreamExt as _};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum TerminalClientMsg {
    Input { data: String },
    Resize { cols: u16, rows: u16 },
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum TerminalServerMsg {
    Output { data: String },
    Exit { code: u32 },
    Error { message: String },
}

fn default_shell() -> String {
    #[cfg(windows)]
    {
        std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_owned())
    }
    #[cfg(not(windows))]
    {
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_owned())
    }
}

/// Runs an interactive PTY attached to `socket` in `cwd`.
pub async fn handle_terminal_ws(socket: WebSocket, cwd: PathBuf, cols: u16, rows: u16) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let cols = cols.clamp(20, 300);
    let rows = rows.clamp(6, 120);

    let pty_system = native_pty_system();
    let pair = match pty_system.openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }) {
        Ok(pair) => pair,
        Err(err) => {
            let msg = TerminalServerMsg::Error { message: format!("Could not open PTY: {err}") };
            if let Ok(text) = serde_json::to_string(&msg) {
                let _ = ws_tx.send(Message::Text(text.into())).await;
            }
            return;
        }
    };

    let shell = default_shell();
    let mut cmd = CommandBuilder::new(&shell);
    #[cfg(not(windows))]
    cmd.arg("-l");
    cmd.cwd(&cwd);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");

    let mut child = match pair.slave.spawn_command(cmd) {
        Ok(child) => child,
        Err(err) => {
            let msg = TerminalServerMsg::Error { message: format!("Could not start shell: {err}") };
            if let Ok(text) = serde_json::to_string(&msg) {
                let _ = ws_tx.send(Message::Text(text.into())).await;
            }
            return;
        }
    };
    drop(pair.slave);

    let mut reader = match pair.master.try_clone_reader() {
        Ok(r) => r,
        Err(err) => {
            let _ = child.kill();
            let msg = TerminalServerMsg::Error { message: format!("Could not read PTY: {err}") };
            if let Ok(text) = serde_json::to_string(&msg) {
                let _ = ws_tx.send(Message::Text(text.into())).await;
            }
            return;
        }
    };
    let writer = match pair.master.take_writer() {
        Ok(w) => w,
        Err(err) => {
            let _ = child.kill();
            let msg = TerminalServerMsg::Error { message: format!("Could not write PTY: {err}") };
            if let Ok(text) = serde_json::to_string(&msg) {
                let _ = ws_tx.send(Message::Text(text.into())).await;
            }
            return;
        }
    };

    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<TerminalServerMsg>(128);
    let (in_tx, mut in_rx) = tokio::sync::mpsc::channel::<TerminalClientMsg>(128);

    // Reader thread: PTY -> WebSocket channel
    std::thread::Builder::new()
        .name("soprano-mobile-pty-read".into())
        .spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let data = String::from_utf8_lossy(&buf[..n]).into_owned();
                        if out_tx.blocking_send(TerminalServerMsg::Output { data }).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let code = child.wait().map(|status| status.exit_code()).unwrap_or(0);
            let _ = out_tx.blocking_send(TerminalServerMsg::Exit { code });
        })
        .ok();

    // Writer thread: WebSocket channel -> PTY + resize
    let master = pair.master;
    std::thread::Builder::new()
        .name("soprano-mobile-pty-write".into())
        .spawn(move || {
            let mut writer = writer;
            while let Some(msg) = in_rx.blocking_recv() {
                match msg {
                    TerminalClientMsg::Input { data } => {
                        if writer.write_all(data.as_bytes()).is_err() {
                            break;
                        }
                        let _ = writer.flush();
                    }
                    TerminalClientMsg::Resize { cols, rows } => {
                        let _ = master.resize(PtySize {
                            rows: rows.clamp(6, 120),
                            cols: cols.clamp(20, 300),
                            pixel_width: 0,
                            pixel_height: 0,
                        });
                    }
                }
            }
        })
        .ok();

    loop {
        tokio::select! {
            Some(server_msg) = out_rx.recv() => {
                let is_exit = matches!(server_msg, TerminalServerMsg::Exit { .. });
                if let Ok(text) = serde_json::to_string(&server_msg)
                    && ws_tx.send(Message::Text(text.into())).await.is_err()
                {
                    break;
                }
                if is_exit {
                    break;
                }
            }
            incoming = ws_rx.next() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    if let Ok(parsed) = serde_json::from_str::<TerminalClientMsg>(&text)
                        && in_tx.send(parsed).await.is_err()
                    {
                        break;
                    }
                }
                Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                Some(Ok(_)) => {}
            }
        }
    }
}
