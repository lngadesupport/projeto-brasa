use anyhow::{Context, Result};
use directories::ProjectDirs;
use rusqlite::{params, Connection};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

#[derive(Clone, Debug)]
pub struct LauncherSettings {
    pub game_dir: Option<PathBuf>,
    pub manifest_url: String,
    pub ambient_effects: bool,
}

impl Default for LauncherSettings {
    fn default() -> Self {
        Self {
            game_dir: None,
            manifest_url: String::new(),
            ambient_effects: true,
        }
    }
}

#[derive(Clone)]
pub struct Store {
    db: Arc<Mutex<Connection>>,
    data_dir: PathBuf,
    cache_dir: PathBuf,
}

impl Store {
    pub fn open() -> Result<Self> {
        let dirs = ProjectDirs::from("com", "AshenFall", "Launcher")
            .context("Não foi possível localizar o diretório de dados do usuário")?;
        let data_dir = dirs.data_dir().to_path_buf();
        let cache_dir = dirs.cache_dir().join("chunks");
        std::fs::create_dir_all(&data_dir)?;
        std::fs::create_dir_all(&cache_dir)?;

        let connection = Connection::open(data_dir.join("launcher.db"))?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        connection.pragma_update(None, "foreign_keys", "ON")?;
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS settings(
                key TEXT PRIMARY KEY NOT NULL,
                value TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS chunks(
                hash TEXT PRIMARY KEY NOT NULL,
                size INTEGER NOT NULL,
                verified_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_chunks_verified_at ON chunks(verified_at);",
        )?;

        Ok(Self {
            db: Arc::new(Mutex::new(connection)),
            data_dir,
            cache_dir,
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    pub fn cached_chunk_path(&self, hash: &str) -> PathBuf {
        self.cache_dir.join(format!("{hash}.zst"))
    }

    pub fn load_settings(&self) -> Result<LauncherSettings> {
        let db = self.db.lock().map_err(|_| anyhow::anyhow!("Banco local indisponível"))?;
        let game_dir: Option<String> = db
            .query_row("SELECT value FROM settings WHERE key='game_dir'", [], |r| r.get(0))
            .ok();
        let manifest_url: String = db
            .query_row("SELECT value FROM settings WHERE key='manifest_url'", [], |r| r.get(0))
            .unwrap_or_default();
        let ambient_effects: String = db
            .query_row("SELECT value FROM settings WHERE key='ambient_effects'", [], |r| r.get(0))
            .unwrap_or_else(|_| "true".to_owned());

        let game_dir = game_dir
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .filter(|path| path.is_dir());

        Ok(LauncherSettings {
            game_dir,
            manifest_url,
            ambient_effects: ambient_effects == "true",
        })
    }

    pub fn save_settings(&self, settings: &LauncherSettings) -> Result<()> {
        let db = self.db.lock().map_err(|_| anyhow::anyhow!("Banco local indisponível"))?;
        let tx = db.unchecked_transaction()?;
        let game_dir = settings
            .game_dir
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default();
        tx.execute(
            "INSERT INTO settings(key,value) VALUES('game_dir',?1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![game_dir],
        )?;
        tx.execute(
            "INSERT INTO settings(key,value) VALUES('manifest_url',?1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![settings.manifest_url],
        )?;
        tx.execute(
            "INSERT INTO settings(key,value) VALUES('ambient_effects',?1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![if settings.ambient_effects { "true" } else { "false" }],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn mark_chunk_verified(&self, hash: &str, size: u64) -> Result<()> {
        let db = self.db.lock().map_err(|_| anyhow::anyhow!("Banco local indisponível"))?;
        db.execute(
            "INSERT INTO chunks(hash,size,verified_at) VALUES(?1,?2,datetime('now'))
             ON CONFLICT(hash) DO UPDATE SET size=excluded.size, verified_at=excluded.verified_at",
            params![hash, size as i64],
        )?;
        Ok(())
    }

    pub fn prune_missing_cache_records(&self) -> Result<usize> {
        let db = self.db.lock().map_err(|_| anyhow::anyhow!("Banco local indisponível"))?;
        let mut statement = db.prepare("SELECT hash FROM chunks")?;
        let hashes = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(statement);

        let missing = hashes
            .into_iter()
            .filter(|hash| !self.cached_chunk_path(hash).is_file())
            .collect::<Vec<_>>();
        for hash in &missing {
            db.execute("DELETE FROM chunks WHERE hash=?1", params![hash])?;
        }
        Ok(missing.len())
    }
}
