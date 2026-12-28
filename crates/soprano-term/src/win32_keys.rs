// Adapted from herdr-app (Apache-2.0)
//! Windows' ConPTY asks its viewer for win32-input-mode (`CSI ?9001h`): key
//! events with their modifiers, which it otherwise loses (Shift+Enter as
//! Ghostty sends it never reaches the program). The request arrives in the program's
//! output. Used for Escape and modified Enter without Kitty; negotiated Kitty input stays
//! with Ghostty's encoder.

const ON: &[u8] = b"\x1b[?9001h";
#[cfg(test)]
const OFF: &[u8] = b"\x1b[?9001l";
const KEEP: usize = ON.len() - 1;

/// Whether the program asked, read from its output as it streams by.
#[derive(Default)]
pub struct Win32Input {
    pub on: bool,
    /// The end of the last write (from its last ESC onward), for a request split across two.
    tail: [u8; KEEP],
    tail_len: u8,
}

impl Win32Input {
    pub fn watch(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let prev_len = usize::from(self.tail_len);
        let mut edge = [0u8; KEEP * 2];
        let mut edge_len = 0usize;

        let found = latest(bytes).or_else(|| {
            if prev_len == 0 {
                return None;
            }
            edge[..prev_len].copy_from_slice(&self.tail[..prev_len]);
            let head_len = bytes.len().min(KEEP);
            edge[prev_len..prev_len + head_len].copy_from_slice(&bytes[..head_len]);
            edge_len = prev_len + head_len;
            latest(&edge[..edge_len])
        });
        if let Some(on) = found {
            self.on = on;
        }

        let tail_src = if bytes.len() >= KEEP {
            &bytes[bytes.len() - KEEP..]
        } else {
            if edge_len == 0 {
                edge[..prev_len].copy_from_slice(&self.tail[..prev_len]);
                edge[prev_len..prev_len + bytes.len()].copy_from_slice(bytes);
                edge_len = prev_len + bytes.len();
            }
            &edge[edge_len.saturating_sub(KEEP)..edge_len]
        };
        // Only a suffix starting at the last ESC can be a prefix of `ON`/`OFF`
        // (neither sequence contains another ESC byte).
        if let Some(esc) = tail_src.iter().rposition(|&b| b == 0x1b) {
            let keep = &tail_src[esc..];
            self.tail[..keep.len()].copy_from_slice(keep);
            self.tail_len = keep.len() as u8;
        } else {
            self.tail_len = 0;
        }
    }
}

/// The last request in `bytes`: on or off, in a single backwards pass over ESC bytes.
fn latest(bytes: &[u8]) -> Option<bool> {
    if bytes.len() < ON.len() {
        return None;
    }
    let mut end = bytes.len() - KEEP;
    while let Some(pos) = bytes[..end].iter().rposition(|&b| b == 0x1b) {
        let rest = &bytes[pos + 1..pos + ON.len()];
        if rest.starts_with(b"[?9001") {
            match rest[6] {
                b'h' => return Some(true),
                b'l' => return Some(false),
                _ => {}
            }
        }
        end = pos;
    }
    None
}

/// Enter pressed and released, as win32-input-mode key events:
/// `CSI Vk;Sc;Uc;Kd;Cs;Rc _` (VK_RETURN, its scan code, the character
/// Windows types, down or up, Shift/left Ctrl/left Alt held, once).
pub fn enter(shift: bool, ctrl: bool, alt: bool) -> Vec<u8> {
    let typed = if ctrl { 10 } else { 13 };
    key(13, 28, typed, shift, ctrl, alt)
}

pub fn escape(shift: bool, ctrl: bool, alt: bool) -> Vec<u8> {
    key(27, 1, 27, shift, ctrl, alt)
}

fn key(vk: u32, scan: u32, typed: u32, shift: bool, ctrl: bool, alt: bool) -> Vec<u8> {
    let held = ((shift as u32) * 0x10) | ((ctrl as u32) * 0x08) | ((alt as u32) * 0x02);
    [1, 0].iter().flat_map(|down| format!("\x1b[{vk};{scan};{typed};{down};{held};1_").into_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watches_single_chunk_and_latest_toggle_wins() {
        let mut w = Win32Input::default();
        w.watch(b"plain output without escapes");
        assert!(!w.on);
        assert_eq!(w.tail_len, 0);

        w.watch(b"before \x1b[?9001h after");
        assert!(w.on);

        w.watch(b"\x1b[?9001h\x1b[31mred\x1b[?9001l");
        assert!(!w.on);

        w.watch(b"\x1b[?9001l...\x1b[?9001h");
        assert!(w.on);
    }

    #[test]
    fn watches_sequences_split_across_any_boundary_and_byte_by_byte() {
        for split in 1..ON.len() {
            let mut w = Win32Input::default();
            w.watch(&ON[..split]);
            assert!(!w.on, "split={split}");
            w.watch(&ON[split..]);
            assert!(w.on, "split={split}");
            w.watch(&OFF[..split]);
            assert!(w.on, "split={split}");
            w.watch(&OFF[split..]);
            assert!(!w.on, "split={split}");
        }

        // Byte-by-byte streaming with preceding false ESCs.
        let mut w = Win32Input::default();
        for &b in b"abc\x1b[?9\x1b[?9001hxyz\x1b[?9001l" {
            w.watch(&[b]);
        }
        assert!(!w.on);

        for &b in b"\x1b[?9\x1b[?9001h" {
            w.watch(&[b]);
        }
        assert!(w.on);
    }
}
