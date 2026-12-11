//! The key store (PLAN 4.1): the static key pair, paired peers and small secrets (the portal
//! restore token) in `$XDG_STATE_HOME/<app>/` (default `~/.local/state/<app>/`).
//!
//! Everything here is secret: the directory is 0700, files are 0600 and written by rename,
//! and nothing in this crate prints a key or a file's content. `ANNEX_STATE_DIR` (debugging)
//! replaces the directory, e.g. to make a viewer look like a new device.
//!
//! Files:
//! - `key`: the 32-byte x25519 private key, raw.
//! - `peers`: one paired peer per line, `<64 hex digits of the public key> <name>`.
//! - any other name: a secret string ([`Store::secret`]).
#![forbid(unsafe_code)]

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use annex_proto::noise::{KEY_LEN, Keypair};

pub type PublicKey = [u8; KEY_LEN];

const KEY_FILE: &str = "key";
const PEERS_FILE: &str = "peers";

#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

/// A paired peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub key: PublicKey,
    pub name: String,
}

impl Store {
    /// The store of `app` (`annex`, `annex-view`), created if needed.
    pub fn open(app: &str) -> io::Result<Self> {
        let dir = match std::env::var_os("ANNEX_STATE_DIR") {
            Some(d) => PathBuf::from(d),
            None => {
                let base = match std::env::var_os("XDG_STATE_HOME") {
                    Some(d) if !d.is_empty() => PathBuf::from(d),
                    _ => {
                        let home = std::env::var_os("HOME").ok_or_else(|| {
                            io::Error::new(ErrorKind::NotFound, "HOME is not set")
                        })?;
                        PathBuf::from(home).join(".local/state")
                    }
                };
                base.join(app)
            }
        };
        Self::at(dir)
    }

    /// A store in `dir`, created (0700) if needed.
    pub fn at(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        // An existing directory keeps its mode; tighten it if others can read it.
        let mode = fs::metadata(&dir)?.permissions().mode();
        if mode & 0o077 != 0 {
            fs::set_permissions(&dir, fs::Permissions::from_mode(mode & !0o077))?;
        }
        Ok(Self { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The static key pair, generated and stored on first use.
    pub fn keypair(&self) -> io::Result<Keypair> {
        let path = self.dir.join(KEY_FILE);
        match fs::File::open(&path) {
            Ok(mut f) => {
                let mut key = [0; KEY_LEN];
                let mut extra = [0; 1];
                f.read_exact(&mut key)
                    .and_then(|_| match f.read(&mut extra)? {
                        0 => Ok(()),
                        _ => Err(ErrorKind::InvalidData.into()),
                    })
                    .map_err(|_| {
                        io::Error::new(
                            ErrorKind::InvalidData,
                            format!("{} is not a 32-byte key", path.display()),
                        )
                    })?;
                Ok(Keypair::from_private(key))
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let kp = Keypair::generate()
                    .map_err(|e| io::Error::other(format!("generate key: {e}")))?;
                // create_new: never overwrite a key another process just wrote.
                let mut f = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&path)?;
                f.write_all(kp.private())?;
                f.sync_all()?;
                Ok(kp)
            }
            Err(e) => Err(e),
        }
    }

    /// Paired peers. A missing file is an empty list; malformed lines are skipped.
    pub fn peers(&self) -> io::Result<Vec<Peer>> {
        let text = match fs::read_to_string(self.dir.join(PEERS_FILE)) {
            Ok(t) => t,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        Ok(text.lines().filter_map(parse_peer).collect())
    }

    /// The paired peer with this key, if any.
    pub fn find_peer(&self, key: &PublicKey) -> io::Result<Option<Peer>> {
        Ok(self.peers()?.into_iter().find(|p| &p.key == key))
    }

    /// Remember a peer (replacing an entry with the same key).
    pub fn add_peer(&self, key: &PublicKey, name: &str) -> io::Result<()> {
        let mut peers = self.peers()?;
        peers.retain(|p| &p.key != key);
        peers.push(Peer {
            key: *key,
            name: clean_name(name),
        });
        let mut text = String::new();
        for p in &peers {
            text.push_str(&hex(&p.key));
            text.push(' ');
            text.push_str(&p.name);
            text.push('\n');
        }
        self.write_atomic(PEERS_FILE, text.as_bytes())
    }

    /// A stored secret string (e.g. the portal restore token), if present.
    pub fn secret(&self, name: &str) -> io::Result<Option<String>> {
        check_name(name)?;
        match fs::read_to_string(self.dir.join(name)) {
            Ok(s) => Ok(Some(s.trim().to_owned()).filter(|s| !s.is_empty())),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn set_secret(&self, name: &str, value: &str) -> io::Result<()> {
        check_name(name)?;
        self.write_atomic(name, value.as_bytes())
    }

    fn write_atomic(&self, name: &str, data: &[u8]) -> io::Result<()> {
        let tmp = self.dir.join(format!(".{name}.tmp"));
        let _ = fs::remove_file(&tmp);
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        fs::rename(&tmp, self.dir.join(name))
    }
}

fn check_name(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name == KEY_FILE
        || name == PEERS_FILE
        || name.starts_with('.')
        || name.contains('/')
    {
        return Err(io::Error::new(ErrorKind::InvalidInput, "bad secret name"));
    }
    Ok(())
}

/// Names come from the other device: one line, printable.
fn clean_name(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let s = s.trim();
    if s.is_empty() { "?".into() } else { s.into() }
}

fn hex(key: &PublicKey) -> String {
    key.iter().map(|b| format!("{b:02x}")).collect()
}

fn parse_peer(line: &str) -> Option<Peer> {
    let (h, name) = line.split_once(' ').unwrap_or((line, ""));
    if h.len() != KEY_LEN * 2 {
        return None;
    }
    let mut key = [0; KEY_LEN];
    for (i, b) in key.iter_mut().enumerate() {
        *b = u8::from_str_radix(h.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(Peer {
        key,
        name: name.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_store() -> Store {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "annex-keys-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        Store::at(dir.join("sub")).unwrap()
    }

    fn mode(p: &Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn key_is_created_once_with_tight_permissions() {
        let s = temp_store();
        assert_eq!(mode(s.dir()), 0o700);
        let a = s.keypair().unwrap();
        let b = s.keypair().unwrap();
        assert_eq!(a.public(), b.public());
        assert_eq!(mode(&s.dir().join(KEY_FILE)), 0o600);
        assert_eq!(fs::metadata(s.dir().join(KEY_FILE)).unwrap().len(), 32);
    }

    #[test]
    fn corrupt_key_is_an_error_not_replaced() {
        let s = temp_store();
        fs::write(s.dir().join(KEY_FILE), [1; 33]).unwrap();
        assert!(s.keypair().is_err());
        assert_eq!(fs::metadata(s.dir().join(KEY_FILE)).unwrap().len(), 33);
    }

    #[test]
    fn existing_dir_is_tightened() {
        let s = temp_store();
        fs::set_permissions(s.dir(), fs::Permissions::from_mode(0o755)).unwrap();
        let s = Store::at(s.dir()).unwrap();
        assert_eq!(mode(s.dir()), 0o700);
    }

    #[test]
    fn peers_round_trip_and_replace() {
        let s = temp_store();
        assert!(s.peers().unwrap().is_empty());
        s.add_peer(&[1; 32], "surface\nrt").unwrap();
        s.add_peer(&[2; 32], "  ").unwrap();
        s.add_peer(&[1; 32], "surface").unwrap();
        let peers = s.peers().unwrap();
        assert_eq!(
            peers,
            vec![
                Peer {
                    key: [2; 32],
                    name: "?".into()
                },
                Peer {
                    key: [1; 32],
                    name: "surface".into()
                }
            ]
        );
        assert_eq!(mode(&s.dir().join(PEERS_FILE)), 0o600);
        assert_eq!(s.find_peer(&[2; 32]).unwrap().unwrap().name, "?");
        assert!(s.find_peer(&[3; 32]).unwrap().is_none());
        // Malformed lines are skipped.
        let mut text = fs::read_to_string(s.dir().join(PEERS_FILE)).unwrap();
        text.push_str("zz nope\n\n");
        fs::write(s.dir().join(PEERS_FILE), text).unwrap();
        assert_eq!(s.peers().unwrap().len(), 2);
    }

    #[test]
    fn secrets() {
        let s = temp_store();
        assert_eq!(s.secret("token").unwrap(), None);
        s.set_secret("token", "abc\n").unwrap();
        assert_eq!(s.secret("token").unwrap().as_deref(), Some("abc"));
        assert_eq!(mode(&s.dir().join("token")), 0o600);
        assert!(s.set_secret("key", "x").is_err());
        assert!(s.set_secret("../x", "x").is_err());
    }
}
