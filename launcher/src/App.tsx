import { useEffect, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { isTauri, invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { Activity, BookOpen, Check, CircleHelp, Cog, Download, FolderOpen, Minus, Play, RefreshCw, ShieldCheck, Skull, Square, X } from "lucide-react";

type Tab = "home" | "notes" | "files" | "settings";
type InstallState = { installed: boolean; gameDir: string | null; executable: string | null; version: string | null };
type UpdateState = "idle" | "checking" | "available" | "current" | "error";

const native = isTauri();

export default function App() {
  const [tab, setTab] = useState<Tab>("home");
  const [connection, setConnection] = useState<"checking" | "online" | "offline">("checking");
  const [install, setInstall] = useState<InstallState>({ installed: false, gameDir: null, executable: null, version: null });
  const [gameDir, setGameDir] = useState("");
  const [manifestUrl, setManifestUrl] = useState("");
  const [particles, setParticles] = useState(true);
  const [launcherVersion, setLauncherVersion] = useState("0.1.0");
  const [update, setUpdate] = useState<UpdateState>("idle");
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState("Verificando instalação local");

  useEffect(() => {
    void refreshInstall();
    if (native) {
      void invoke<string>("get_launcher_version").then(setLauncherVersion).catch(() => undefined);
      void invoke<{ gameDir?: string; manifestUrl?: string; particles?: boolean }>("get_settings")
        .then(s => { setGameDir(s.gameDir ?? ""); setManifestUrl(s.manifestUrl ?? ""); setParticles(s.particles ?? true); })
        .catch(() => undefined);
      void checkConnection();
    } else {
      setConnection(navigator.onLine ? "online" : "offline");
    }
    const online = () => setConnection("online");
    const offline = () => setConnection("offline");
    window.addEventListener("online", online);
    window.addEventListener("offline", offline);
    return () => { window.removeEventListener("online", online); window.removeEventListener("offline", offline); };
  }, []);

  async function refreshInstall() {
    if (!native) { setStatus("Abra pelo aplicativo Tauri para acessar a instalação local."); return; }
    try {
      const value = await invoke<InstallState>("get_installation_status");
      setInstall(value);
      setGameDir(value.gameDir ?? "");
      setStatus(value.installed ? "Instalação local encontrada" : "Jogo ainda não instalado");
    } catch (error) { setStatus(String(error)); }
  }

  async function checkConnection() {
    try {
      const ok = await invoke<boolean>("check_patch_server");
      setConnection(ok ? "online" : "offline");
    } catch { setConnection("offline"); }
  }

  async function play() {
    if (!install.installed) { setStatus("Selecione a pasta que contém o executável do jogo."); return; }
    setBusy(true);
    setStatus("Iniciando o jogo instalado localmente…");
    try {
      await invoke("launch_game");
      setStatus("Processo do jogo iniciado");
    } catch (error) { setStatus(String(error)); }
    finally { setBusy(false); }
  }

  async function checkUpdates() {
    if (!native) { setUpdate("error"); setStatus("Atualizações exigem o aplicativo desktop."); return; }
    setUpdate("checking");
    setBusy(true);
    try {
      const result = await invoke<{ available: boolean; version: string }>("check_for_updates");
      setUpdate(result.available ? "available" : "current");
      setStatus(result.available ? `Atualização disponível: ${result.version}` : "O jogo está atualizado");
    } catch (error) {
      setUpdate("error");
      setStatus(`Atualização indisponível: ${String(error)}. O jogo local continua disponível.`);
    } finally { setBusy(false); }
  }

  async function installUpdates() {
    setBusy(true);
    setStatus("Baixando e aplicando arquivos da atualização…");
    try {
      await invoke("install_updates");
      setUpdate("current");
      await refreshInstall();
      setStatus("Atualização concluída");
    } catch (error) { setStatus(`Falha na atualização: ${String(error)}`); }
    finally { setBusy(false); }
  }

  async function chooseFolder() {
    if (!native) return;
    try {
      const selected = await open({ directory: true, multiple: false, title: "Selecione a pasta do jogo" });
      if (typeof selected === "string") {
        await invoke("set_game_directory", { path: selected });
        setGameDir(selected);
        await refreshInstall();
      }
    } catch (error) { setStatus(String(error)); }
  }

  async function saveSettings() {
    try {
      await invoke("save_launcher_settings", { gameDir, manifestUrl, particles });
      setStatus("Configurações salvas");
      await refreshInstall();
      await checkConnection();
    } catch (error) { setStatus(String(error)); }
  }

  async function windowAction(action: "minimize" | "maximize" | "close") {
    if (!native) return;
    const win = getCurrentWindow();
    if (action === "minimize") await win.minimize();
    if (action === "maximize") await win.toggleMaximize();
    if (action === "close") await win.close();
  }

  const tabs: { id: Tab; label: string; icon: typeof Skull }[] = [
    { id: "home", label: "INÍCIO", icon: Skull },
    { id: "notes", label: "NOTAS DE PATCH", icon: BookOpen },
    { id: "files", label: "MODS / ARQUIVOS", icon: FolderOpen },
    { id: "settings", label: "CONFIGURAÇÕES", icon: Cog }
  ];

  return (
    <main className={`launcher ${particles ? "embers-on" : ""}`}>
      <div className="stone-frame">
        <header className="titlebar" data-tauri-drag-region>
          <div className="brand-mark"><Skull size={19} strokeWidth={1.35}/><span>ASHEN FALL</span></div>
          <nav className="top-nav">
            {tabs.map(({ id, label }) => (
              <button key={id} className={tab === id ? "nav-item active" : "nav-item"} onClick={() => setTab(id)}>{label}</button>
            ))}
          </nav>
          <div className="title-meta">
            <span className={`connection ${connection}`}><i/>{connection === "online" ? "ONLINE" : connection === "offline" ? "MODO OFFLINE" : "VERIFICANDO"}</span>
            <span className="version">v{launcherVersion}</span>
          </div>
          <div className="window-controls">
            <button aria-label="Minimizar" onClick={() => void windowAction("minimize")}><Minus size={14}/></button>
            <button aria-label="Maximizar" onClick={() => void windowAction("maximize")}><Square size={12}/></button>
            <button className="close" aria-label="Fechar" onClick={() => void windowAction("close")}><X size={15}/></button>
          </div>
        </header>

        <section className="content">
          {tab === "home" && <div className="hero">
            <div className="hero-art" aria-hidden="true"><div className="art-shape shape-one"/><div className="art-shape shape-two"/><div className="ash-glow"/></div>
            <div className="hero-copy">
              <div className="eyebrow"><span/> DARK FANTASY <b/> ACTION RPG</div>
              <div className="official-logo-slot">
                <small>IDENTIDADE DO JOGO</small>
                <div className="logo-slot-label">LOGO OFICIAL</div>
                <small className="logo-note">O asset original será exibido sem qualquer alteração.</small>
              </div>
              <p className="tagline">O mundo aguarda além das cinzas.</p>
              <div className="ornament"><i/><span/><i/></div>
              <div className="install-state">
                <i className={install.installed ? "state-dot good" : "state-dot"}/>
                <div><strong>{install.installed ? "JOGO INSTALADO" : "NENHUMA INSTALAÇÃO DETECTADA"}</strong><small>{status}</small></div>
              </div>
              <div className="actions">
                <button className="play-button" disabled={!install.installed || busy} onClick={() => void play()}><Play size={16} fill="currentColor"/> JOGAR</button>
                <button className="secondary-button" disabled={busy} onClick={() => void checkUpdates()}><RefreshCw size={15}/> VERIFICAR ATUALIZAÇÕES</button>
              </div>
              {update === "available" && <button className="install-button" disabled={busy} onClick={() => void installUpdates()}><Download size={15}/> BAIXAR E INSTALAR ATUALIZAÇÃO</button>}
            </div>
            <div className="hero-footer"><span>ASHEN FALL <b>·</b> WINDOWS</span><span>BUILD {install.version ?? "—"}</span></div>
          </div>}

          {tab === "notes" && <div className="page-panel">
            <div className="section-kicker">REGISTROS DO REINO</div><h1>NOTAS DE PATCH</h1>
            <article className="note-card"><span className="note-date">HISTÓRICO DE VERSÕES</span><h2>Notas de atualização</h2><p>As notas serão publicadas junto ao manifesto de cada versão. Configure o endereço do manifesto para habilitar a consulta remota.</p></article>
          </div>}

          {tab === "files" && <div className="page-panel">
            <div className="section-kicker">CONTEÚDO LOCAL</div><h1>MODS / ARQUIVOS</h1>
            <article className="note-card"><h2>Pasta do jogo</h2><p>{gameDir || "Nenhuma pasta configurada"}</p><button className="secondary-button" onClick={() => void chooseFolder()}><FolderOpen size={15}/> LOCALIZAR INSTALAÇÃO</button></article>
            <article className="note-card"><h2>Integridade local</h2><p>O estado dos arquivos locais pode ser consultado sem conexão com o servidor de patches.</p><button className="secondary-button" onClick={() => void refreshInstall()}><ShieldCheck size={15}/> VERIFICAR INSTALAÇÃO</button></article>
          </div>}

          {tab === "settings" && <div className="page-panel">
            <div className="section-kicker">AJUSTES DO LAUNCHER</div><h1>CONFIGURAÇÕES</h1>
            <div className="settings-form">
              <label>DIRETÓRIO DO JOGO<div className="input-row"><input value={gameDir} onChange={e => setGameDir(e.target.value)} placeholder="C:\Jogos\AshenFall"/><button onClick={() => void chooseFolder()} aria-label="Selecionar pasta"><FolderOpen size={15}/></button></div></label>
              <label>ENDEREÇO DO MANIFESTO HTTPS<input value={manifestUrl} onChange={e => setManifestUrl(e.target.value)} placeholder="https://cdn.exemplo.com/ashen/manifest.json"/></label>
              <label className="toggle-row"><span>PARTÍCULAS AMBIENTAIS<small>Desative para reduzir animações.</small></span><input type="checkbox" checked={particles} onChange={e => setParticles(e.target.checked)}/></label>
              <button className="play-button save-button" onClick={() => void saveSettings()}><Check size={15}/> SALVAR CONFIGURAÇÕES</button>
            </div>
          </div>}
        </section>
        <footer className="statusbar"><span><Activity size={13}/>{status}</span><span><CircleHelp size={13}/> LAUNCHER {launcherVersion}</span></footer>
      </div>
    </main>
  );
}
