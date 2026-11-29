mod updater;

use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
};
use tauri::{Manager, State};

#[derive(Clone)]
struct AppState {
    game_dir: Arc<Mutex<Option<PathBuf>>>,
    manifest_url: Arc<Mutex<Option<String>>>,
    particles: Arc<Mutex<bool>>,
    child: Arc<Mutex<Option<Child>>>,
    db: Arc<Mutex<rusqlite::Connection>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InstallationStatus {
    installed: bool,
    game_dir: Option<String>,
    executable: Option<String>,
    version: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LauncherSettings {
    game_dir: Option<String>,
    manifest_url: Option<String>,
    particles: bool,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct SettingsRecord {
    game_dir: Option<String>,
    manifest_url: Option<String>,
    particles: Option<bool>,
}

fn error_text<E: std::fmt::Display>(error: E) -> String {
    error.to_string()
}

fn find_game_executable(root: &Path) -> Option<PathBuf> {
    const KNOWN: [&str; 4] = ["AshenFall.exe", "ASHENFALL.exe", "Ashen Fall.exe", "Game.exe"];
    KNOWN
        .iter()
        .map(|name| root.join(name))
        .find(|path| path.is_file())
        .or_else(|| {
            walkdir::WalkDir::new(root)
                .max_depth(4)
                .follow_links(false)
                .into_iter()
                .filter_map(Result::ok)
                .find(|entry| {
                    entry.file_type().is_file()
                        && entry
                            .path()
                            .extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
                })
                .map(|entry| entry.path().to_path_buf())
        })
}

fn save_setting(state: &AppState, key: &str, value: &str) -> Result<(), String> {
    state
        .db
        .lock()
        .map_err(error_text)?
        .execute(
            "INSERT INTO settings(key, value) VALUES(?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            rusqlite::params![key, value],
        )
        .map_err(error_text)?;
    Ok(())
}

#[tauri::command]
fn get_launcher_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[tauri::command]
fn get_settings(state: State<'_, AppState>) -> Result<LauncherSettings, String> {
    let game_dir = state
        .game_dir
        .lock()
        .map_err(error_text)?
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned());
    let manifest_url = state
        .manifest_url
        .lock()
        .map_err(error_text)?
        .clone();
    let particles = *state.particles.lock().map_err(error_text)?;
    Ok(LauncherSettings {
        game_dir,
        manifest_url,
        particles,
    })
}

#[tauri::command]
fn get_installation_status(state: State<'_, AppState>) -> Result<InstallationStatus, String> {
    let root = state.game_dir.lock().map_err(error_text)?.clone();
    let executable = root.as_deref().and_then(find_game_executable);
    Ok(InstallationStatus {
        installed: executable.is_some(),
        game_dir: root.map(|path| path.to_string_lossy().into_owned()),
        executable: executable.map(|path| path.to_string_lossy().into_owned()),
        version: None,
    })
}

#[tauri::command]
fn set_game_directory(path: String, state: State<'_, AppState>) -> Result<(), String> {
    let selected = PathBuf::from(path);
    if !selected.is_dir() {
        return Err("A pasta selecionada não existe.".into());
    }
    let selected = selected.canonicalize().map_err(error_text)?;
    *state.game_dir.lock().map_err(error_text)? = Some(selected.clone());
    save_setting(state.inner(), "game_dir", &selected.to_string_lossy())
}

#[tauri::command]
fn launch_game(state: State<'_, AppState>) -> Result<(), String> {
    let root = state
        .game_dir
        .lock()
        .map_err(error_text)?
        .clone()
        .ok_or_else(|| "Diretório do jogo não configurado.".to_string())?;
    let executable = find_game_executable(&root)
        .ok_or_else(|| "Executável do jogo não encontrado na pasta configurada.".to_string())?;

    let mut process = state.child.lock().map_err(error_text)?;
    if let Some(child) = process.as_mut() {
        match child.try_wait().map_err(error_text)? {
            None => return Ok(()),
            Some(_) => *process = None,
        }
    }

    let working_dir = executable.parent().unwrap_or(root.as_path());
    let child = Command::new(&executable)
        .current_dir(working_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(error_text)?;
    *process = Some(child);
    Ok(())
}

#[tauri::command]
async fn check_patch_server(state: State<'_, AppState>) -> bool {
    let address = state
        .manifest_url
        .lock()
        .ok()
        .and_then(|value| value.clone());
    let Some(address) = address else {
        return false;
    };

    reqwest::Client::new()
        .head(address)
        .timeout(std::time::Duration::from_secs(4))
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

#[tauri::command]
async fn check_for_updates(state: State<'_, AppState>) -> Result<updater::UpdateCheck, String> {
    updater::check(state.inner()).await
}

#[tauri::command]
async fn install_updates(state: State<'_, AppState>) -> Result<(), String> {
    updater::install(state.inner()).await
}

#[tauri::command]
fn save_launcher_settings(
    game_dir: String,
    manifest_url: String,
    particles: bool,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let parsed = url::Url::parse(&manifest_url).map_err(error_text)?;
    if parsed.scheme() != "https" {
        return Err("O endereço do manifesto deve usar HTTPS.".into());
    }

    let selected_dir = if game_dir.trim().is_empty() {
        None
    } else {
        let path = PathBuf::from(game_dir.trim());
        if !path.is_dir() {
            return Err("O diretório do jogo não existe.".into());
        }
        Some(path.canonicalize().map_err(error_text)?)
    };

    *state.game_dir.lock().map_err(error_text)? = selected_dir.clone();
    *state.manifest_url.lock().map_err(error_text)? = Some(manifest_url.clone());
    *state.particles.lock().map_err(error_text)? = particles;

    save_setting(
        state.inner(),
        "game_dir",
        selected_dir
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default()
            .as_str(),
    )?;
    save_setting(state.inner(), "manifest_url", &manifest_url)?;
    save_setting(state.inner(), "particles", if particles { "true" } else { "false" })?;
    Ok(())
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let directories = directories::ProjectDirs::from("com", "AshenFall", "Launcher")
                .ok_or_else(|| std::io::Error::other("Diretório de dados indisponível"))?;
            std::fs::create_dir_all(directories.data_dir())?;

            let database = rusqlite::Connection::open(directories.data_dir().join("launcher.db"))?;
            database.pragma_update(None, "journal_mode", "WAL")?;
            database.execute_batch(
                "CREATE TABLE IF NOT EXISTS settings(
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS chunks(
                    hash TEXT PRIMARY KEY,
                    size INTEGER NOT NULL,
                    verified_at TEXT NOT NULL
                 );",
            )?;

            let record = SettingsRecord {
                game_dir: database
                    .query_row("SELECT value FROM settings WHERE key='game_dir'", [], |row| row.get(0))
                    .ok(),
                manifest_url: database
                    .query_row("SELECT value FROM settings WHERE key='manifest_url'", [], |row| row.get(0))
                    .ok(),
                particles: database
                    .query_row("SELECT value FROM settings WHERE key='particles'", [], |row| row.get::<_, String>(0))
                    .ok()
                    .and_then(|value| value.parse().ok()),
            };

            let game_dir = record
                .game_dir
                .map(PathBuf::from)
                .filter(|path| path.is_dir());
            app.manage(AppState {
                game_dir: Arc::new(Mutex::new(game_dir)),
                manifest_url: Arc::new(Mutex::new(record.manifest_url.filter(|value| !value.is_empty()))),
                particles: Arc::new(Mutex::new(record.particles.unwrap_or(true))),
                child: Arc::new(Mutex::new(None)),
                db: Arc::new(Mutex::new(database)),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_launcher_version,
            get_settings,
            get_installation_status,
            set_game_directory,
            launch_game,
            check_patch_server,
            check_for_updates,
            install_updates,
            save_launcher_settings
        ])
        .run(tauri::generate_context!())
        .expect("erro ao iniciar o launcher ASHEN FALL");
}
