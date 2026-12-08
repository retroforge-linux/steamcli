//! The saved login: account name, SteamID and refresh token (plus Steam
//! Guard machine data, so email codes aren't asked again).
//!
//! Stored in the desktop keyring (Secret Service over D-Bus) when one is
//! running, else in `<config>/credentials.json` with mode 0600. Choose with
//! `STEAMCLI_TOKEN_STORE=auto|keyring|file` (default `auto`: keyring, falling
//! back to the file).
//!
//! The keyring calls block, and may run their own async runtime: call the
//! stores from `tokio::task::spawn_blocking`, never directly on a runtime thread.

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const KEYRING_SERVICE: &str = "steamcli";
const KEYRING_USER: &str = "default";
const FILE_NAME: &str = "credentials.json";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credentials {
    pub account_name: String,
    pub steam_id: u64,
    pub refresh_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_data: Option<String>,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("account_name", &self.account_name)
            .field("steam_id", &self.steam_id)
            .field("refresh_token", &"[REDACTED]")
            .field(
                "guard_data",
                &self.guard_data.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl From<auth::Tokens> for Credentials {
    fn from(t: auth::Tokens) -> Self {
        Self {
            account_name: t.account_name,
            steam_id: t.steam_id,
            refresh_token: t.refresh_token,
            guard_data: t.guard_data,
        }
    }
}

/// Somewhere to keep one [`Credentials`].
pub trait TokenStore: Send + Sync {
    fn load(&self) -> Result<Option<Credentials>>;
    /// Returns where the credentials went, for the user.
    fn save(&self, creds: &Credentials) -> Result<String>;
    /// `true` if something was removed.
    fn remove(&self) -> Result<bool>;
}

/// Which store to use (`STEAMCLI_TOKEN_STORE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreKind {
    Auto,
    Keyring,
    File,
}

impl StoreKind {
    pub fn parse(value: Option<&str>) -> Result<Self> {
        match value.map(str::trim) {
            None | Some("") | Some("auto") => Ok(Self::Auto),
            Some("keyring") => Ok(Self::Keyring),
            Some("file") => Ok(Self::File),
            Some(other) => Err(Error::Store(format!(
                "STEAMCLI_TOKEN_STORE must be auto, keyring or file (got {other:?})"
            ))),
        }
    }

    pub fn from_env() -> Result<Self> {
        Self::parse(std::env::var("STEAMCLI_TOKEN_STORE").ok().as_deref())
    }
}

/// The store selected by `kind`, keeping the file in `config_dir`.
pub fn open(kind: StoreKind, config_dir: &Path) -> Result<Arc<dyn TokenStore>> {
    let file = FileStore::new(config_dir);
    Ok(match kind {
        StoreKind::File => Arc::new(file),
        StoreKind::Keyring => Arc::new(KeyringStore::open()?),
        StoreKind::Auto => {
            let keyring = KeyringStore::open()
                .inspect_err(|e| tracing::debug!("no keyring: {e}"))
                .ok()
                .map(|k| Box::new(k) as Box<dyn TokenStore>);
            Arc::new(AutoStore { keyring, file })
        }
    })
}

/// `credentials.json`, readable only by the user.
pub struct FileStore {
    path: PathBuf,
}

impl FileStore {
    pub fn new(dir: &Path) -> Self {
        Self {
            path: dir.join(FILE_NAME),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn io(&self, what: &str, source: std::io::Error) -> Error {
        Error::Io {
            context: format!("{what} {}", self.path.display()),
            source,
        }
    }
}

impl TokenStore for FileStore {
    fn load(&self) -> Result<Option<Credentials>> {
        let data = match std::fs::read(&self.path) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(self.io("cannot read", e)),
        };
        tighten_permissions(&self.path);
        serde_json::from_slice(&data)
            .map(Some)
            .map_err(|e| Error::Store(format!("{} is corrupt: {e}", self.path.display())))
    }

    fn save(&self, creds: &Credentials) -> Result<String> {
        let dir = self.path.parent().unwrap_or(Path::new("."));
        create_private_dir(dir).map_err(|e| self.io("cannot use the folder of", e))?;
        let json = serde_json::to_vec_pretty(creds).map_err(|e| Error::Store(e.to_string()))?;
        // Write a fresh private temp file (random name, never an existing
        // file or symlink), then rename it over the real one: never a
        // half-written or briefly world-readable credentials file.
        let tmp = self
            .path
            .with_extension(format!("tmp-{}", auth::random_hex(8)));
        write_private(&tmp, &json).map_err(|e| self.io("cannot write", e))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            self.io("cannot write", e)
        })?;
        Ok(self.path.display().to_string())
    }

    fn remove(&self) -> Result<bool> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(self.io("cannot remove", e)),
        }
    }
}

/// Create `dir` (0700) if needed. An existing folder that other users can
/// write to is refused: they could swap files under us.
#[cfg(unix)]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let mode = std::fs::metadata(dir)?.permissions().mode();
    if mode & 0o022 != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "other users can write to it (mode {:o}); use a private folder",
                mode & 0o777
            ),
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

/// Write `data` to a new file only the user can read. Fails if `path`
/// exists in any form (`O_EXCL` also refuses symlinks).
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(data)?;
    f.sync_all()
}

/// A credentials file others can read is made private again (with a warning).
fn tighten_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Ok(meta) = std::fs::metadata(path) else {
            return;
        };
        if meta.permissions().mode() & 0o077 != 0 {
            tracing::warn!(
                "{} was readable by other users; making it private",
                path.display()
            );
            if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
                tracing::warn!("cannot chmod {}: {e}", path.display());
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// One entry in the desktop keyring.
pub struct KeyringStore {
    entry: keyring_core::Entry,
}

impl KeyringStore {
    /// The Secret Service keyring (GNOME Keyring, KWallet, KeePassXC, …).
    pub fn open() -> Result<Self> {
        let store = zbus_secret_service_keyring_store::Store::new().map_err(keyring_err)?;
        Self::in_store(store)
    }

    pub fn in_store(store: Arc<keyring_core::CredentialStore>) -> Result<Self> {
        let entry = keyring_core::Entry::new_in_store(&store, KEYRING_SERVICE, KEYRING_USER)
            .map_err(keyring_err)?;
        Ok(Self { entry })
    }
}

fn keyring_err(e: keyring_core::Error) -> Error {
    Error::Store(format!("keyring: {e}"))
}

impl TokenStore for KeyringStore {
    fn load(&self) -> Result<Option<Credentials>> {
        match self.entry.get_password() {
            Ok(json) => serde_json::from_str(&json)
                .map(Some)
                .map_err(|e| Error::Store(format!("keyring entry is corrupt: {e}"))),
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(e) => Err(keyring_err(e)),
        }
    }

    fn save(&self, creds: &Credentials) -> Result<String> {
        let json = serde_json::to_string(creds).map_err(|e| Error::Store(e.to_string()))?;
        self.entry.set_password(&json).map_err(keyring_err)?;
        Ok("the system keyring".into())
    }

    fn remove(&self) -> Result<bool> {
        match self.entry.delete_credential() {
            Ok(()) => Ok(true),
            Err(keyring_core::Error::NoEntry) => Ok(false),
            Err(e) => Err(keyring_err(e)),
        }
    }
}

/// The keyring when it works, else the file. Never leaves a copy in both.
pub struct AutoStore {
    pub keyring: Option<Box<dyn TokenStore>>,
    pub file: FileStore,
}

impl TokenStore for AutoStore {
    fn load(&self) -> Result<Option<Credentials>> {
        if let Some(k) = &self.keyring {
            match k.load() {
                Ok(Some(c)) => return Ok(Some(c)),
                Ok(None) => {}
                Err(e) => tracing::warn!("{e}; trying {}", self.file.path().display()),
            }
        }
        self.file.load()
    }

    fn save(&self, creds: &Credentials) -> Result<String> {
        if let Some(k) = &self.keyring {
            match k.save(creds) {
                Ok(place) => {
                    if let Err(e) = self.file.remove() {
                        tracing::warn!("could not remove the old credentials file: {e}");
                    }
                    return Ok(place);
                }
                Err(e) => tracing::warn!("{e}; saving to a file instead"),
            }
        }
        self.file.save(creds)
    }

    /// Removes both copies. A keyring failure is reported (after still
    /// removing the file): "logged out" must not leave a usable token behind.
    fn remove(&self) -> Result<bool> {
        let from_keyring = self.keyring.as_ref().map(|k| k.remove());
        let from_file = self.file.remove()?;
        let from_keyring = from_keyring.transpose()?.unwrap_or(false);
        Ok(from_file || from_keyring)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn creds() -> Credentials {
        Credentials {
            account_name: "alice".into(),
            steam_id: 76561197960287930,
            refresh_token: "secret.jwt.value".into(),
            guard_data: Some("guard-blob".into()),
        }
    }

    /// A keyring that is always locked.
    struct Broken;
    impl TokenStore for Broken {
        fn load(&self) -> Result<Option<Credentials>> {
            Err(Error::Store("keyring: locked".into()))
        }
        fn save(&self, _: &Credentials) -> Result<String> {
            Err(Error::Store("keyring: locked".into()))
        }
        fn remove(&self) -> Result<bool> {
            Err(Error::Store("keyring: locked".into()))
        }
    }

    fn mock_keyring() -> KeyringStore {
        KeyringStore::in_store(keyring_core::mock::Store::new().unwrap()).unwrap()
    }

    #[test]
    fn parses_store_kind() {
        assert_eq!(StoreKind::parse(None).unwrap(), StoreKind::Auto);
        assert_eq!(StoreKind::parse(Some(" file ")).unwrap(), StoreKind::File);
        assert_eq!(
            StoreKind::parse(Some("keyring")).unwrap(),
            StoreKind::Keyring
        );
        assert!(StoreKind::parse(Some("vault")).is_err());
    }

    #[test]
    fn debug_hides_secrets() {
        let dbg = format!("{:?}", creds());
        assert!(dbg.contains("alice"));
        assert!(
            !dbg.contains("secret.jwt.value") && !dbg.contains("guard-blob"),
            "{dbg}"
        );
    }

    #[test]
    fn converts_from_auth_tokens() {
        let t = auth::Tokens {
            account_name: "bob".into(),
            steam_id: 7,
            refresh_token: "r".into(),
            access_token: "a".into(),
            guard_data: None,
        };
        let c = Credentials::from(t);
        assert_eq!(
            (
                c.account_name.as_str(),
                c.steam_id,
                c.refresh_token.as_str()
            ),
            ("bob", 7, "r")
        );
    }

    #[test]
    fn file_store_round_trip_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::new(&dir.path().join("nested/steamcli"));

        assert_eq!(store.load().unwrap(), None);
        let place = store.save(&creds()).unwrap();
        assert_eq!(store.load().unwrap(), Some(creds()));

        assert!(place.ends_with("credentials.json"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(store.path()), 0o600);
            assert_eq!(mode(store.path().parent().unwrap()), 0o700);
        }
        assert!(store.remove().unwrap());
        assert!(!store.remove().unwrap());
    }

    #[test]
    fn file_store_reports_corrupt_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::new(dir.path());
        std::fs::write(store.path(), b"{not json").unwrap();

        let err = store.load().unwrap_err();

        assert!(err.to_string().contains("corrupt"), "{err}");
    }

    #[test]
    fn keyring_store_round_trip() {
        let store = mock_keyring();

        assert_eq!(store.load().unwrap(), None);
        assert_eq!(store.save(&creds()).unwrap(), "the system keyring");
        assert_eq!(store.load().unwrap(), Some(creds()));
        assert!(store.remove().unwrap());
        assert_eq!(store.load().unwrap(), None);
    }

    #[test]
    fn auto_prefers_keyring_and_drops_stale_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = FileStore::new(dir.path());
        file.save(&creds()).unwrap();
        let auto = AutoStore {
            keyring: Some(Box::new(mock_keyring())),
            file: FileStore::new(dir.path()),
        };

        assert_eq!(auto.save(&creds()).unwrap(), "the system keyring");

        assert!(!file.path().exists(), "no second copy on disk");
        assert_eq!(auto.load().unwrap(), Some(creds()));
        assert!(auto.remove().unwrap());
        assert!(!auto.remove().unwrap());
    }

    #[test]
    fn auto_falls_back_to_file_when_keyring_fails() {
        let dir = tempfile::tempdir().unwrap();
        let auto = AutoStore {
            keyring: Some(Box::new(Broken)),
            file: FileStore::new(dir.path()),
        };

        let place = auto.save(&creds()).unwrap();

        assert!(place.ends_with("credentials.json"));
        assert_eq!(auto.load().unwrap(), Some(creds()));
        let err = auto.remove().unwrap_err();
        assert!(
            err.to_string().contains("locked"),
            "keyring failure is reported: {err}"
        );
        assert!(!auto.file.path().exists(), "the file is still removed");
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_folder_others_can_write_to() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o777)).unwrap();

        let err = FileStore::new(dir.path()).save(&creds()).unwrap_err();

        assert!(err.to_string().contains("other users can write"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn loading_makes_a_readable_file_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::new(dir.path());
        store.save(&creds()).unwrap();
        std::fs::set_permissions(store.path(), std::fs::Permissions::from_mode(0o644)).unwrap();

        assert_eq!(store.load().unwrap(), Some(creds()));

        let mode = std::fs::metadata(store.path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn save_leaves_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::new(dir.path());

        store.save(&creds()).unwrap();
        store.save(&creds()).unwrap();

        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("credentials.json")]);
    }

    #[test]
    fn open_file_kind_uses_config_dir() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(StoreKind::File, dir.path()).unwrap();

        store.save(&creds()).unwrap();

        assert!(dir.path().join("credentials.json").exists());
    }
}
