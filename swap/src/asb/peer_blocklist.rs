//! Peers the operator refuses swaps from (fork, 03/12/2026).
//!
//! A taker (`12D3KooW...9HgiVxkR`) opened two swaps of 0.26 and 0.36 BTC, locked its Bitcoin and
//! our Monero, then never sent the encrypted signature: 55 XMR immobilised for days each time.
//! The maker has no per-peer control, and a restart is needed for `max_buy_btc`, so this list is
//! read from a file and re-read when its mtime changes, like `ask_spread`.
//!
//! One entry per line: `<peer id> [unix expiry] [# reason]`. Blank lines and `#` lines are
//! ignored, so is a line that does not parse (never a reason to drop the whole list). Without an
//! expiry the entry never lapses. Only NEW swap setups are refused: a blocked peer keeps its
//! connection and the swaps it already has run to their end.

use libp2p::PeerId;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// File name inside the maker's data directory (`data.dir` of config.toml).
pub const BLOCKLIST_FILE: &str = "blocked_peers.txt";

/// The blocked peers and the file they come from.
#[derive(Debug)]
pub struct PeerBlocklist {
    path: PathBuf,
    mtime: Option<SystemTime>,
    /// Peer -> unix expiry (`None`: never).
    peers: HashMap<PeerId, Option<u64>>,
}

impl PeerBlocklist {
    /// An empty list read from `<data_dir>/blocked_peers.txt`; call [`Self::reload_if_changed`].
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(BLOCKLIST_FILE),
            mtime: None,
            peers: HashMap::new(),
        }
    }

    /// An inert list (no file is ever read): used when the data directory is unknown.
    pub fn disabled() -> Self {
        Self {
            path: PathBuf::new(),
            mtime: None,
            peers: HashMap::new(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.peers.is_empty()
    }

    /// True when `peer` is listed and its expiry (if any) is still ahead of `now_unix`.
    pub fn is_blocked(&self, peer: &PeerId, now_unix: u64) -> bool {
        match self.peers.get(peer) {
            Some(Some(expiry)) => *expiry > now_unix,
            Some(None) => true,
            None => false,
        }
    }

    /// Re-read the file when its mtime changed. Returns `Some(entries)` after a reload.
    ///
    /// A missing file empties the list (removing the file lifts every block). An unreadable
    /// file keeps the list in force and is retried on the next call.
    pub async fn reload_if_changed(&mut self) -> Option<usize> {
        if self.path.as_os_str().is_empty() {
            return None;
        }
        let mtime = match tokio::fs::metadata(&self.path).await {
            Ok(meta) => meta.modified().ok(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if self.peers.is_empty() && self.mtime.is_none() {
                    return None;
                }
                self.peers.clear();
                self.mtime = None;
                return Some(0);
            }
            Err(_) => return None,
        };
        if mtime.is_some() && self.mtime == mtime {
            return None;
        }
        let text = tokio::fs::read_to_string(&self.path).await.ok()?;
        self.peers = parse(&text);
        self.mtime = mtime;
        Some(self.peers.len())
    }
}

/// Parse the file's text; lines that do not parse are skipped.
pub fn parse(text: &str) -> HashMap<PeerId, Option<u64>> {
    let mut peers = HashMap::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        let mut fields = line.split_whitespace();
        let Some(Ok(peer)) = fields.next().map(str::parse::<PeerId>) else {
            continue;
        };
        let expiry = match fields.next() {
            None => None,
            Some(raw) => match raw.parse::<u64>() {
                Ok(expiry) => Some(expiry),
                Err(_) => continue,
            },
        };
        peers.insert(peer, expiry);
    }
    peers
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEER: &str = "12D3KooWSkhNcfp8wpFUqw3TY45Zs9cyTAo7HG9VBNok9HgiVxkR";
    const OTHER: &str = "12D3KooWAFX9kzkhks54mSj6zwWkvcFd5KkHMkBRTb7f3uvNv1uL";

    fn peer(raw: &str) -> PeerId {
        raw.parse().unwrap()
    }

    #[test]
    fn parses_entries_comments_expiry_and_skips_garbage() {
        let text = format!(
            "# header\n\n{PEER}  # two unsigned swaps\nnot-a-peer\n{OTHER} 2000000000 # until\n{PEER}x 1\n"
        );
        let peers = parse(&text);
        assert_eq!(peers.len(), 2);
        assert_eq!(peers[&peer(PEER)], None);
        assert_eq!(peers[&peer(OTHER)], Some(2_000_000_000));
    }

    #[test]
    fn a_bad_expiry_skips_the_line_only() {
        let peers = parse(&format!("{PEER} soon\n{OTHER}\n"));
        assert_eq!(peers.len(), 1);
        assert!(peers.contains_key(&peer(OTHER)));
    }

    #[test]
    fn expiry_lapses_and_unknown_peers_pass() {
        let mut list = PeerBlocklist::disabled();
        list.peers = parse(&format!("{PEER} 100\n{OTHER}\n"));
        assert!(list.is_blocked(&peer(PEER), 99));
        assert!(!list.is_blocked(&peer(PEER), 100));
        assert!(list.is_blocked(&peer(OTHER), u64::MAX));
        assert!(!list.is_blocked(&PeerId::random(), 0));
    }

    #[tokio::test]
    async fn reloads_on_change_and_a_removed_file_lifts_the_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let mut list = PeerBlocklist::new(dir.path());
        assert_eq!(
            list.reload_if_changed().await,
            None,
            "no file, nothing to do"
        );

        std::fs::write(dir.path().join(BLOCKLIST_FILE), format!("{PEER}\n")).unwrap();
        assert_eq!(list.reload_if_changed().await, Some(1));
        assert!(list.is_blocked(&peer(PEER), 0));
        assert_eq!(list.reload_if_changed().await, None, "same mtime");

        std::fs::remove_file(dir.path().join(BLOCKLIST_FILE)).unwrap();
        assert_eq!(list.reload_if_changed().await, Some(0));
        assert!(!list.is_blocked(&peer(PEER), 0));
    }

    #[tokio::test]
    async fn a_disabled_list_never_reads() {
        let mut list = PeerBlocklist::disabled();
        assert_eq!(list.reload_if_changed().await, None);
        assert!(list.is_empty());
    }
}
