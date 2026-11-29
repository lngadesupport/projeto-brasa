use crate::{
    patch::{PatchEngine, PatchProgress, UpdateReport},
    storage::{LauncherSettings, Store},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, RwLock},
};
use tokio::sync::mpsc::UnboundedSender;

#[derive(Clone, Debug)]
pub struct Installation {
    pub installed: bool,
    pub root: Option<PathBuf>,
    pub executable: Option<PathBuf>,
}

pub struct LauncherCore {
    store: Arc<Store>,
    settings: RwLock<LauncherSettings>,
    child: Mutex<Option<Child>>,
    patch: PatchEngine,
}

impl LauncherCore {
    pub fn open() -> Result<Arc<Self>> {
        let store = Arc::new(Store::open()?);
        let settings = store.load_settings()?;
        let patch = PatchEngine::new(store.clone())?;
        Ok(Arc::new(Self {
            store,
            settings: RwLock::new(settings),
            child: Mutex::new(None),
            patch,
        }))
    }

    pub fn settings(&self) -> Result<LauncherSettings> {
        Ok(self.settings.read()
            .map_err(|_| anyhow::anyhow!("Configuração local indisponível"))?
            .clone())
    }

    pub fn save_settings(&self, mut settings: LauncherSettings) -> Result<()> {
        settings.manifest_url = settings.manifest_url.trim().to_owned();
        if !settings.manifest_url.is_empty() {
            let url = url::Url::parse(&settings.manifest_url).context("URL do manifesto inválida")?;
            ensure!(url.scheme() == "https", "O servidor de patches precisa usar HTTPS");
            ensure!(url.username().is_empty() && url.password().is_none(), "Não inclua credenciais na URL");
        }

        if let Some(path) = settings.game_dir.as_mut() {
            ensure!(
                path.exists() || path.parent().is_some_and(Path::is_dir),
                "A pasta pai do destino de instalação não existe"
            );
            if path.exists() {
                ensure!(path.is_dir(), "O destino de instalação não é uma pasta");
            } else {
                std::fs::create_dir_all(&path)
                    .context("Não foi possível criar a pasta de instalação")?;
            }
            *path = path.canonicalize()?;
        }

        self.store.save_settings(&settings)?;
        *self.settings.write()
            .map_err(|_| anyhow::anyhow!("Configuração local indisponível"))? = settings;
        Ok(())
    }

    pub fn set_game_directory(&self, path: PathBuf) -> Result<()> {
        ensure!(
            path.exists() || path.parent().is_some_and(Path::is_dir),
            "A pasta pai do destino não existe"
        );
        if path.exists() {
            ensure!(path.is_dir(), "O destino selecionado não é uma pasta");
        } else {
            std::fs::create_dir_all(&path)
                .context("Não foi possível criar o destino de instalação")?;
        }
        let mut settings = self.settings()?;
        settings.game_dir = Some(path.canonicalize()?);
        self.save_settings(settings)
    }

    pub fn installation(&self) -> Result<Installation> {
        let settings = self.settings()?;
        let root = settings.game_dir;
        let executable = root.as_deref().and_then(find_game_executable);
        Ok(Installation {
            installed: executable.is_some(),
            root,
            executable,
        })
    }

    pub fn launch_game(&self) -> Result<()> {
        let installation = self.installation()?;
        let root = installation.root.context("Configure a pasta do jogo primeiro")?;
        let executable = installation.executable.context("Executável do jogo não encontrado")?;

        let mut slot = self.child.lock()
            .map_err(|_| anyhow::anyhow!("Supervisor do jogo indisponível"))?;
        if let Some(child) = slot.as_mut() {
            match child.try_wait()? {
                None => return Ok(()),
                Some(_) => *slot = None,
            }
        }

        let working_dir = executable.parent().unwrap_or(root.as_path());
        let child = Command::new(&executable)
            .current_dir(working_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("Não foi possível iniciar o processo do jogo")?;
        *slot = Some(child);
        Ok(())
    }

    pub async fn check_connection(&self) -> Result<()> {
        let url = self.settings()?.manifest_url;
        ensure!(!url.is_empty(), "Servidor de patches não configurado");
        self.patch.fetch_manifest(&url).await.map(|_| ())
    }

    pub async fn check_updates(&self) -> Result<UpdateReport> {
        let settings = self.settings()?;
        let address = settings.manifest_url;
        ensure!(!address.is_empty(), "Configure o endereço do manifesto nas configurações");
        let root = settings.game_dir.context("Configure a pasta do jogo primeiro")?;
        self.patch.check(&address, &root).await
    }

    pub async fn install_updates(
        &self,
        progress: UnboundedSender<PatchProgress>,
    ) -> Result<()> {
        {
            let mut child_slot = self.child.lock()
                .map_err(|_| anyhow::anyhow!("Supervisor do jogo indisponível"))?;
            if let Some(child) = child_slot.as_mut() {
                match child.try_wait()? {
                    None => bail!("Feche o jogo antes de instalar uma atualização."),
                    Some(_) => *child_slot = None,
                }
            }
        }
        let settings = self.settings()?;
        let address = settings.manifest_url;
        ensure!(!address.is_empty(), "Configure o endereço do manifesto nas configurações");
        let root = settings.game_dir.context("Configure a pasta do jogo primeiro")?;
        self.patch.install(&address, &root, progress).await
    }

    pub fn prune_cache(&self) -> Result<usize> {
        self.store.prune_missing_cache_records()
    }
}

fn find_game_executable(root: &Path) -> Option<PathBuf> {
    const KNOWN: [&str; 4] = [
        "AshenFall.exe",
        "ASHENFALL.exe",
        "Ashen Fall.exe",
        "Game.exe",
    ];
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
                        && entry.path().extension()
                            .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
                })
                .map(|entry| entry.path().to_path_buf())
        })
}
