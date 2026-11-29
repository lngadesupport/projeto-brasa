use crate::{
    backend::{Installation, LauncherCore},
    patch::{PatchProgress, UpdateReport},
    storage::LauncherSettings,
};
use eframe::egui::{self, Align, Color32, FontId, Layout, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    runtime::{Builder, Runtime},
    sync::mpsc::{self, UnboundedReceiver, UnboundedSender},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Home,
    Notes,
    Files,
    Settings,
}

enum UiMessage {
    Connection(Result<(), String>),
    UpdateCheck(Result<UpdateReport, String>),
    Progress(PatchProgress),
    InstallComplete(Result<(), String>),
}

pub struct LauncherApp {
    core: Arc<LauncherCore>,
    ctx: egui::Context,
    runtime: Runtime,
    tx: UnboundedSender<UiMessage>,
    rx: UnboundedReceiver<UiMessage>,
    tab: Tab,
    installation: Installation,
    game_dir_input: String,
    manifest_url_input: String,
    ambient_effects: bool,
    online: Option<bool>,
    busy: bool,
    status: String,
    update_report: Option<UpdateReport>,
    patch_progress: Option<PatchProgress>,
    logo: Option<egui::TextureHandle>,
    shell: egui::TextureHandle,
    settings_open: bool,
    maximized: bool,
}

impl LauncherApp {
    pub fn new(cc: &eframe::CreationContext<'_>, core: Arc<LauncherCore>) -> Self {
        configure_theme(&cc.egui_ctx);
        let settings = core.settings().unwrap_or_default();
        let installation = core.installation().unwrap_or(Installation {
            installed: false,
            root: settings.game_dir.clone(),
            executable: None,
        });
        let (tx, rx) = mpsc::unbounded_channel();
        let runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("ashen-net")
            .enable_all()
            .build()
            .expect("Não foi possível inicializar o runtime Tokio");
        let logo = load_official_logo(&cc.egui_ctx);
        let shell = load_shell(&cc.egui_ctx);

        let mut app = Self {
            core,
            ctx: cc.egui_ctx.clone(),
            runtime,
            tx,
            rx,
            tab: Tab::Home,
            installation,
            game_dir_input: settings.game_dir
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default(),
            manifest_url_input: settings.manifest_url,
            ambient_effects: settings.ambient_effects,
            online: None,
            busy: false,
            status: "Launcher iniciado".to_owned(),
            update_report: None,
            patch_progress: None,
            logo,
            shell,
            settings_open: false,
            maximized: false,
        };
        app.refresh_connection();
        app
    }

    fn refresh_installation(&mut self) {
        match self.core.installation() {
            Ok(installation) => {
                self.game_dir_input = installation.root.as_ref()
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.installation = installation;
            }
            Err(error) => self.status = error.to_string(),
        }
    }

    fn refresh_connection(&mut self) {
        let core = self.core.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        self.runtime.spawn(async move {
            let result = core.check_connection().await.map_err(|error| error.to_string());
            let _ = tx.send(UiMessage::Connection(result));
            ctx.request_repaint();
        });
    }

    fn check_updates(&mut self) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.update_report = None;
        self.status = "Consultando manifesto remoto…".to_owned();
        let core = self.core.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        self.runtime.spawn(async move {
            let result = core.check_updates().await.map_err(|error| error.to_string());
            let _ = tx.send(UiMessage::UpdateCheck(result));
            ctx.request_repaint();
        });
    }

    fn install_updates(&mut self) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.patch_progress = None;
        self.status = "Preparando atualização diferencial…".to_owned();
        let core = self.core.clone();
        let tx = self.tx.clone();
        let (progress_tx, mut progress_rx) = mpsc::unbounded_channel();
        let progress_to_ui = tx.clone();
        let progress_ctx = self.ctx.clone();
        self.runtime.spawn(async move {
            while let Some(progress) = progress_rx.recv().await {
                if progress_to_ui.send(UiMessage::Progress(progress)).is_err() {
                    break;
                }
                progress_ctx.request_repaint();
            }
        });
        let complete_ctx = self.ctx.clone();
        self.runtime.spawn(async move {
            let result = core.install_updates(progress_tx).await.map_err(|error| error.to_string());
            let _ = tx.send(UiMessage::InstallComplete(result));
            complete_ctx.request_repaint();
        });
    }

    fn choose_game_folder(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Selecione a pasta de instalação do ASHEN FALL")
            .pick_folder()
        {
            self.game_dir_input = path.to_string_lossy().into_owned();
            match self.core.set_game_directory(path) {
                Ok(()) => {
                    self.refresh_installation();
                    self.status = "Diretório do jogo atualizado".to_owned();
                }
                Err(error) => self.status = error.to_string(),
            }
        }
    }

    fn save_settings(&mut self) {
        let game_dir = if self.game_dir_input.trim().is_empty() {
            None
        } else {
            let path = PathBuf::from(self.game_dir_input.trim());
            if !path.is_dir() {
                self.status = "A pasta informada não existe".to_owned();
                return;
            }
            Some(path)
        };
        let settings = LauncherSettings {
            game_dir,
            manifest_url: self.manifest_url_input.trim().to_owned(),
            ambient_effects: self.ambient_effects,
        };
        match self.core.save_settings(settings) {
            Ok(()) => {
                self.refresh_installation();
                self.refresh_connection();
                self.status = "Configurações salvas".to_owned();
            }
            Err(error) => self.status = error.to_string(),
        }
    }

    fn play_game(&mut self) {
        match self.core.launch_game() {
            Ok(()) => self.status = "Jogo iniciado".to_owned(),
            Err(error) => self.status = error.to_string(),
        }
    }

    fn poll_messages(&mut self, ctx: &egui::Context) {
        while let Ok(message) = self.rx.try_recv() {
            match message {
                UiMessage::Connection(result) => {
                    self.online = Some(result.is_ok());
                    if let Err(error) = result {
                        self.status = format!("Modo offline: {error}");
                    }
                }
                UiMessage::UpdateCheck(result) => {
                    self.busy = false;
                    match result {
                        Ok(report) => {
                            if report.changed_files == 0 {
                                self.status = format!("ASHEN FALL está atualizado · versão {}", report.version);
                            } else {
                                self.status = format!(
                                    "{} arquivos precisam de atualização · {} para baixar",
                                    report.changed_files,
                                    format_bytes(report.download_bytes)
                                );
                            }
                            self.update_report = Some(report);
                        }
                        Err(error) => {
                            self.status = format!("Atualização indisponível: {error}. O jogo local continua disponível.");
                        }
                    }
                }
                UiMessage::Progress(progress) => {
                    self.patch_progress = Some(progress);
                    ctx.request_repaint();
                }
                UiMessage::InstallComplete(result) => {
                    self.busy = false;
                    self.patch_progress = None;
                    match result {
                        Ok(()) => self.status = "Atualização concluída e arquivos instalados".to_owned(),
                        Err(error) => self.status = format!("Falha na atualização: {error}"),
                    }
                    self.refresh_installation();
                    ctx.request_repaint();
                }
            }
        }
    }

    fn title_bar(&mut self, root_ui: &mut egui::Ui) {
        let ctx = root_ui.ctx().clone();
        egui::Panel::top("title_bar")
            .exact_size(44.0)
            .frame(egui::Frame::new().fill(Color32::from_rgb(25, 21, 17)).inner_margin(0.0))
            .show(root_ui, |ui| {
                ui.horizontal_centered(|ui| {
                    let (brand_rect, drag_response) =
                        ui.allocate_exact_size(Vec2::new(178.0, 42.0), Sense::drag());
                    ui.painter().text(
                        brand_rect.left_center() + Vec2::new(2.0, 0.0),
                        egui::Align2::LEFT_CENTER,
                        "ASHEN FALL",
                        FontId::new(13.0, egui::FontFamily::Proportional),
                        Color32::from_rgb(189, 151, 91),
                    );
                    if drag_response.drag_started_by(egui::PointerButton::Primary) {
                        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }

                    for (tab, title) in [
                        (Tab::Home, "INÍCIO"),
                        (Tab::Notes, "NOTAS DE PATCH"),
                        (Tab::Files, "MODS / ARQUIVOS"),
                        (Tab::Settings, "CONFIGURAÇÕES"),
                    ] {
                        let active = self.tab == tab;
                        let color = if active {
                            Color32::from_rgb(222, 198, 153)
                        } else {
                            Color32::from_rgb(137, 124, 103)
                        };
                        let button = egui::Button::new(
                            RichText::new(title).size(10.0).color(color),
                        )
                        .fill(if active {
                            Color32::from_rgb(48, 38, 27)
                        } else {
                            Color32::TRANSPARENT
                        })
                        .stroke(Stroke::new(
                            if active { 1.0 } else { 0.0 },
                            Color32::from_rgb(132, 100, 57),
                        ));
                        if ui.add(button).clicked() {
                            self.tab = tab;
                        }
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if title_control(ui, "×", Color32::from_rgb(119, 52, 42)) {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        if title_control(ui, if self.maximized { "❐" } else { "□" }, Color32::from_rgb(48, 42, 34)) {
                            self.maximized = !self.maximized;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(self.maximized));
                        }
                        if title_control(ui, "—", Color32::from_rgb(48, 42, 34)) {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                        }
                        ui.add_space(10.0);
                        let (label, dot) = match self.online {
                            Some(true) => ("ONLINE", Color32::from_rgb(131, 153, 105)),
                            Some(false) => ("MODO OFFLINE", Color32::from_rgb(160, 101, 69)),
                            None => ("VERIFICANDO", Color32::from_rgb(147, 126, 91)),
                        };
                        ui.colored_label(dot, "●");
                        ui.label(RichText::new(label).size(9.0).color(Color32::from_rgb(180, 165, 137)));
                        ui.add_space(10.0);
                    });
                });
                let y = ui.max_rect().bottom();
                ui.painter().line_segment(
                    [Pos2::new(ui.min_rect().left(), y), Pos2::new(ui.max_rect().right(), y)],
                    Stroke::new(1.0, Color32::from_rgb(117, 87, 52)),
                );
            });
    }

    fn status_bar(&self, root_ui: &mut egui::Ui) {
        egui::Panel::bottom("status_bar")
            .exact_size(27.0)
            .frame(egui::Frame::new().fill(Color32::from_rgb(19, 16, 13)).inner_margin(0.0))
            .show(root_ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(RichText::new("◆").size(9.0).color(Color32::from_rgb(149, 115, 68)));
                    ui.label(RichText::new(&self.status).size(11.0).color(Color32::from_rgb(143, 129, 106)));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(concat!("LAUNCHER ", env!("CARGO_PKG_VERSION")))
                            .size(9.0).color(Color32::from_rgb(111, 99, 81)));
                    });
                });
            });
    }

    fn home_view(&mut self, ui: &mut egui::Ui) {
        let rect = ui.max_rect();
        paint_hero(ui, rect, self.ambient_effects);
        ui.horizontal_top(|ui| {
            ui.add_space(68.0);
            ui.vertical(|ui| {
                ui.add_space(54.0);
                ui.label(RichText::new("DARK FANTASY  ·  ACTION RPG")
                    .size(10.0).strong().color(Color32::from_rgb(169, 138, 91)));
                ui.add_space(25.0);

                if let Some(logo) = &self.logo {
                    let native_size = logo.size_vec2();
                    let scale = (390.0 / native_size.x).min(138.0 / native_size.y).min(1.0);
                    ui.add(egui::Image::new((logo.id(), native_size * scale)));
                } else {
                    ui.label(RichText::new("ARTE OFICIAL NÃO ENCONTRADA")
                        .size(9.0).color(Color32::from_rgb(118, 99, 72)));
                    ui.add_space(72.0);
                }

                ui.add_space(12.0);
                ui.label(RichText::new("O mundo aguarda além das cinzas.")
                    .size(19.0).italics().color(Color32::from_rgb(181, 164, 137)));
                ui.add_space(25.0);
                ui.horizontal(|ui| {
                    let state = if self.installation.installed {
                        Color32::from_rgb(133, 153, 105)
                    } else {
                        Color32::from_rgb(153, 91, 62)
                    };
                    ui.colored_label(state, "●");
                    ui.vertical(|ui| {
                        ui.label(RichText::new(if self.installation.installed {
                            "JOGO INSTALADO"
                        } else {
                            "NENHUMA INSTALAÇÃO DETECTADA"
                        }).size(10.0).strong().color(Color32::from_rgb(199, 181, 149)));
                        ui.label(RichText::new(self.installation.executable.as_ref()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "Selecione a pasta de instalação nas configurações.".to_owned()))
                            .size(10.0).color(Color32::from_rgb(115, 104, 87)));
                    });
                });
                ui.add_space(20.0);
                ui.horizontal(|ui| {
                    if self.installation.installed {
                        let play = egui::Button::new(
                            RichText::new("▶   JOGAR").size(12.0).strong().color(Color32::from_rgb(231, 212, 175)),
                        )
                        .min_size(Vec2::new(162.0, 44.0))
                        .fill(Color32::from_rgb(68, 49, 29))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(161, 125, 73)));
                        if ui.add_enabled(!self.busy, play).clicked() {
                            self.play_game();
                        }

                        let update = egui::Button::new(
                            RichText::new("VERIFICAR ATUALIZAÇÕES").size(9.0).color(Color32::from_rgb(188, 171, 143)),
                        )
                        .min_size(Vec2::new(180.0, 44.0))
                        .fill(Color32::from_rgb(33, 29, 24))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(83, 68, 47)));
                        if ui.add_enabled(!self.busy, update).clicked() {
                            self.check_updates();
                        }
                    } else {
                        let install = egui::Button::new(
                            RichText::new("INSTALAR JOGO").size(11.0).strong().color(Color32::from_rgb(231, 212, 175)),
                        )
                        .min_size(Vec2::new(190.0, 44.0))
                        .fill(Color32::from_rgb(68, 49, 29))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(161, 125, 73)));
                        if ui.add_enabled(!self.busy, install).clicked() {
                            if self.installation.root.is_some() {
                                self.check_updates();
                            } else {
                                self.tab = Tab::Settings;
                                self.status = "Defina a pasta de destino e o manifesto nas configurações.".to_owned();
                            }
                        }

                        let destination = egui::Button::new(
                            RichText::new("CONFIGURAR DESTINO").size(9.0).color(Color32::from_rgb(188, 171, 143)),
                        )
                        .min_size(Vec2::new(180.0, 44.0))
                        .fill(Color32::from_rgb(33, 29, 24))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(83, 68, 47)));
                        if ui.add(destination).clicked() {
                            self.tab = Tab::Settings;
                        }
                    }
                });

                if let Some(report) = &self.update_report {
                    if report.changed_files > 0 {
                        ui.add_space(10.0);
                        let update_button = egui::Button::new(
                            RichText::new(format!("BAIXAR E APLICAR · {}", format_bytes(report.download_bytes)))
                                .size(10.0).strong().color(Color32::from_rgb(230, 207, 169)),
                        )
                        .min_size(Vec2::new(300.0, 36.0))
                        .fill(Color32::from_rgb(48, 37, 25))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(153, 115, 62)));
                        if ui.add_enabled(!self.busy, update_button).clicked() {
                            self.install_updates();
                        }
                    }
                }

                if self.busy || self.patch_progress.is_some() {
                    ui.add_space(12.0);
                    let fraction = self.patch_progress.as_ref().map(|progress| {
                        if progress.total_compressed_bytes == 0 {
                            0.0
                        } else {
                            (progress.received_bytes as f32 / progress.total_compressed_bytes as f32).clamp(0.0, 1.0)
                        }
                    });
                    let caption = self.patch_progress.as_ref().map(|progress| {
                        format!("ATUALIZANDO · BLOCO {} / {}", progress.current_chunk, progress.total_chunks)
                    }).unwrap_or_else(|| "VERIFICANDO ATUALIZAÇÕES…".to_owned());
                    animated_ember_progress(ui, fraction, 350.0, &caption, self.busy);
                    if let Some(progress) = &self.patch_progress {
                        ui.label(RichText::new(&progress.current_file).size(9.0)
                            .color(Color32::from_rgb(125, 111, 90)));
                    }
                }
            });
        });
    }

    fn notes_view(&self, ui: &mut egui::Ui) {
        section_header(ui, "REGISTROS DO REINO", "NOTAS DE PATCH");
        ui.add_space(18.0);
        framed_panel(ui, |ui| {
            ui.label(RichText::new("HISTÓRICO DE VERSÕES").size(9.0).color(Color32::from_rgb(151, 120, 77)));
            ui.add_space(7.0);
            ui.label(RichText::new("Notas de atualização").size(17.0).strong().color(Color32::from_rgb(207, 188, 151)));
            ui.label(RichText::new("As notas de versão serão publicadas com cada manifesto do jogo.").size(13.0)
                .color(Color32::from_rgb(143, 128, 103)));
        });
    }

    fn files_view(&mut self, ui: &mut egui::Ui) {
        section_header(ui, "CONTEÚDO LOCAL", "MODS / ARQUIVOS");
        ui.add_space(18.0);
        framed_panel(ui, |ui| {
            ui.label(RichText::new("PASTA DO JOGO").size(9.0).color(Color32::from_rgb(151, 120, 77)));
            ui.add_space(5.0);
            ui.label(RichText::new(if self.game_dir_input.is_empty() { "Nenhuma pasta configurada" } else { &self.game_dir_input })
                .size(12.0).color(Color32::from_rgb(185, 169, 140)));
            ui.add_space(12.0);
            if ui.button("SELECIONAR PASTA…").clicked() {
                self.choose_game_folder();
            }
            ui.add_space(16.0);
            ui.label(RichText::new("INTEGRIDADE DA INSTALAÇÃO").size(9.0).color(Color32::from_rgb(151, 120, 77)));
            ui.label(RichText::new(if self.installation.installed {
                "Executável do jogo localizado."
            } else {
                "Nenhum executável conhecido foi localizado nesta instalação."
            }).size(12.0).color(Color32::from_rgb(185, 169, 140)));
            if ui.button("ATUALIZAR ESTADO LOCAL").clicked() {
                self.refresh_installation();
            }
        });
    }

    fn settings_view(&mut self, ui: &mut egui::Ui) {
        section_header(ui, "AJUSTES DO LAUNCHER", "CONFIGURAÇÕES");
        ui.add_space(18.0);
        framed_panel(ui, |ui| {
            ui.set_max_width(690.0);
            ui.label(RichText::new("DIRETÓRIO DE INSTALAÇÃO").size(9.0).color(Color32::from_rgb(164, 139, 100)));
            ui.horizontal(|ui| {
                ui.add_sized([520.0, 32.0], egui::TextEdit::singleline(&mut self.game_dir_input)
                    .font(FontId::proportional(12.0)));
                if ui.button("PROCURAR").clicked() {
                    self.choose_game_folder();
                }
            });
            ui.add_space(15.0);
            ui.label(RichText::new("URL HTTPS DO MANIFESTO").size(9.0).color(Color32::from_rgb(164, 139, 100)));
            ui.add_sized([570.0, 32.0], egui::TextEdit::singleline(&mut self.manifest_url_input)
                .hint_text("https://cdn.seudominio.com/ashen/manifest.json")
                .font(FontId::proportional(12.0)));
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.ambient_effects, "PARTÍCULAS AMBIENTAIS");
                ui.label(RichText::new("Efeito discreto de cinzas, desativável para economizar recursos.")
                    .size(10.0).color(Color32::from_rgb(124, 112, 94)));
            });
            ui.add_space(16.0);
            if ui.button("SALVAR CONFIGURAÇÕES").clicked() {
                self.save_settings();
            }
        });
    }
}

impl eframe::App for LauncherApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_messages(&ctx);

        let screen = ui.max_rect();
        let painter = ui.painter();
        painter.rect_filled(screen, 0.0, Color32::from_rgb(8, 7, 6));
        paint_architectural_border(ui);
        paint_home_dashboard(
            ui,
            screen,
            self.installation.installed,
            self.busy,
            &self.status,
            self.patch_progress.as_ref(),
            self.update_report.as_ref(),
        );
        paint_native_controls(
            ui,
            screen,
            self.installation.installed,
            self.busy,
            self.update_report.as_ref(),
        );

        // A arte enviada já contém a janela inteira. As respostas invisíveis
        // ficam alinhadas sobre os controles gravados na própria imagem.
        let drag_area = shell_zone(screen, 0.12, 0.10, 0.62, 0.72);
        let drag = ui.interact(drag_area, egui::Id::new("ashen-shell-drag"), Sense::drag());
        if drag.drag_started_by(egui::PointerButton::Primary) {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }

        let gear = ui.interact(
            shell_zone(screen, 0.025, 0.045, 0.085, 0.145),
            egui::Id::new("ashen-shell-settings"),
            Sense::click(),
        );
        if gear.clicked() {
            self.settings_open = true;
        }

        let update = ui.interact(
            shell_zone(screen, 0.765, 0.715, 0.205, 0.09),
            egui::Id::new("ashen-shell-update"),
            Sense::click(),
        );
        if update.clicked() && !self.busy {
            if self.update_report.as_ref().is_some_and(|report| report.changed_files > 0) {
                self.install_updates();
            } else {
                self.check_updates();
            }
        }

        let play = ui.interact(
            shell_zone(screen, 0.755, 0.80, 0.225, 0.17),
            egui::Id::new("ashen-shell-play"),
            Sense::click(),
        );
        if play.clicked() && !self.busy {
            if self.installation.installed {
                self.play_game();
            } else {
                self.status = "Selecione a pasta do jogo nas configurações.".to_owned();
                self.settings_open = true;
            }
        }

        let minimize = ui.interact(
            shell_zone(screen, 0.86, 0.045, 0.033, 0.065),
            egui::Id::new("ashen-shell-minimize"),
            Sense::click(),
        );
        if minimize.clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }

        let maximize = ui.interact(
            shell_zone(screen, 0.895, 0.045, 0.035, 0.065),
            egui::Id::new("ashen-shell-maximize"),
            Sense::click(),
        );
        if maximize.clicked() {
            self.maximized = !self.maximized;
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(self.maximized));
        }

        let close = ui.interact(
            shell_zone(screen, 0.932, 0.045, 0.04, 0.065),
            egui::Id::new("ashen-shell-close"),
            Sense::click(),
        );
        if close.clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        paint_asset_progress(
            ui,
            screen,
            self.shell.id(),
            self.busy,
            self.patch_progress.as_ref(),
            self.installation.installed,
            self.update_report.as_ref(),
        );

        if self.settings_open {
            let mut open = self.settings_open;
            let mut close_requested = false;
            egui::Window::new("CONFIGURAÇÕES")
                .id(egui::Id::new("ashen-settings-dialog"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .fixed_size(Vec2::new(540.0, 300.0))
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .frame(
                    egui::Frame::new()
                        .fill(Color32::from_rgb(20, 16, 13))
                        .stroke(Stroke::new(1.5, Color32::from_rgb(137, 95, 55)))
                        .inner_margin(egui::Margin::same(18)),
                )
                .show(&ctx, |ui| {
                    ui.label(RichText::new("PASTA DE INSTALAÇÃO").size(10.0)
                        .color(Color32::from_rgb(205, 166, 107)));
                    ui.horizontal(|ui| {
                        ui.add_sized([390.0, 30.0], egui::TextEdit::singleline(&mut self.game_dir_input));
                        if ui.button("PROCURAR").clicked() {
                            self.choose_game_folder();
                        }
                    });
                    ui.add_space(12.0);
                    ui.label(RichText::new("ENDEREÇO DO MANIFESTO DE ATUALIZAÇÃO").size(10.0)
                        .color(Color32::from_rgb(205, 166, 107)));
                    ui.add_sized(
                        [480.0, 30.0],
                        egui::TextEdit::singleline(&mut self.manifest_url_input)
                            .hint_text("https://servidor/ashen/manifest.json"),
                    );
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui.button("SALVAR").clicked() {
                            self.save_settings();
                        }
                        if ui.button("FECHAR").clicked() {
                            close_requested = true;
                        }
                        ui.label(RichText::new(&self.status).size(10.0)
                            .color(Color32::from_rgb(166, 145, 116)));
                    });
                });
            self.settings_open = open && !close_requested;
        }

        if self.busy {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }
}


/// Barra de progresso em estilo brasa: o preenchimento acompanha os bytes
/// recebidos e as faíscas diagonais se deslocam enquanto a operação está ativa.
/// Sem progresso conhecido, a faixa iluminada percorre a barra em modo indeterminado.
fn animated_ember_progress(
    ui: &mut egui::Ui,
    fraction: Option<f32>,
    width: f32,
    caption: &str,
    animate: bool,
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 28.0), Sense::hover());
    let painter = ui.painter();
    let outer = Color32::from_rgb(25, 18, 14);
    let track = Color32::from_rgb(12, 10, 9);
    let ember = Color32::from_rgb(218, 105, 35);
    let glow = Color32::from_rgb(255, 174, 65);
    painter.rect_filled(rect, 2.0, outer);
    let inner = rect.shrink2(Vec2::new(4.0, 4.0));
    painter.rect_filled(inner, 1.0, track);

    let time = ui.ctx().input(|input| input.time);
    let phase = if animate { (time * 72.0) as f32 } else { 0.0 };
    let fill_width = if let Some(value) = fraction {
        inner.width() * value.clamp(0.0, 1.0)
    } else if animate {
        inner.width() * 0.30
    } else {
        0.0
    };
    let fill_rect = if fraction.is_some() {
        Rect::from_min_max(inner.left_top(), Pos2::new(inner.left() + fill_width, inner.bottom()))
    } else {
        let start = inner.left() + (phase % (inner.width() + fill_width)) - fill_width;
        Rect::from_min_max(
            Pos2::new(start.max(inner.left()), inner.top()),
            Pos2::new((start + fill_width).min(inner.right()), inner.bottom()),
        )
    };

    let clipped = painter.with_clip_rect(fill_rect.intersect(inner));
    clipped.rect_filled(fill_rect, 1.0, ember);
    let stripe_step = 24.0;
    let offset = phase % stripe_step;
    let mut x = inner.left() - inner.height() + offset;
    while x < inner.right() {
        clipped.line_segment(
            [Pos2::new(x, inner.bottom()), Pos2::new(x + inner.height(), inner.top())],
            Stroke::new(7.0, glow),
        );
        x += stripe_step;
    }
    painter.rect_stroke(rect, 2.0, Stroke::new(1.5, Color32::from_rgb(117, 76, 43)), egui::StrokeKind::Inside);
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        caption,
        FontId::proportional(10.0),
        Color32::from_rgb(255, 220, 170),
    );
}


fn paint_native_controls(
    ui: &egui::Ui,
    bounds: Rect,
    installed: bool,
    busy: bool,
    report: Option<&UpdateReport>,
) {
    let painter = ui.painter();
    let gold = Color32::from_rgb(202, 158, 97);
    let pale = Color32::from_rgb(235, 219, 191);
    let muted = Color32::from_rgb(148, 126, 97);

    let gear = shell_zone(bounds, 0.025, 0.045, 0.085, 0.10);
    painter.rect_filled(gear, 4.0, Color32::from_rgb(23, 19, 16));
    painter.rect_stroke(gear, 4.0, Stroke::new(1.5, gold), egui::StrokeKind::Inside);
    painter.text(gear.center(), egui::Align2::CENTER_CENTER, "⚙",
        FontId::proportional((bounds.width() * 0.035).clamp(22.0, 38.0)), pale);

    let update = shell_zone(bounds, 0.765, 0.715, 0.205, 0.09);
    painter.rect_filled(update, 3.0, Color32::from_rgb(43, 32, 23));
    painter.rect_stroke(update, 3.0, Stroke::new(1.5, gold), egui::StrokeKind::Inside);
    painter.text(
        update.center(),
        egui::Align2::CENTER_CENTER,
        if busy { "ATUALIZANDO…" } else if report.is_some_and(|r| r.changed_files > 0) { "INSTALAR ATUALIZAÇÃO" } else { "VERIFICAR ATUALIZAÇÕES" },
        FontId::proportional((bounds.width() * 0.010).clamp(10.0, 14.0)),
        pale,
    );

    let play = shell_zone(bounds, 0.755, 0.80, 0.225, 0.17);
    painter.rect_filled(play.expand(3.0), 4.0, Color32::from_rgb(8, 6, 5));
    painter.rect_filled(play, 3.0, Color32::from_rgb(101, 51, 26));
    painter.rect_stroke(play, 3.0, Stroke::new(2.0, Color32::from_rgb(212, 159, 88)), egui::StrokeKind::Inside);
    painter.line_segment(
        [Pos2::new(play.left() + 9.0, play.top() + 5.0), Pos2::new(play.right() - 9.0, play.top() + 5.0)],
        Stroke::new(1.0, Color32::from_rgb(232, 187, 125)),
    );
    painter.text(
        play.center(),
        egui::Align2::CENTER_CENTER,
        if installed { "JOGAR" } else { "CONFIGURAR JOGO" },
        FontId::proportional((bounds.width() * 0.022).clamp(19.0, 29.0)),
        pale,
    );

    let title = shell_zone(bounds, 0.83, 0.045, 0.135, 0.065);
    painter.text(
        title.center(),
        egui::Align2::CENTER_CENTER,
        "ASHEN FALL",
        FontId::proportional((bounds.width() * 0.014).clamp(13.0, 18.0)),
        gold,
    );

    let controls = [
        (0.86, "-"),
        (0.895, "□"),
        (0.932, "×"),
    ];
    for (x, glyph) in controls {
        let r = shell_zone(bounds, x, 0.045, 0.033, 0.065);
        painter.rect_filled(r, 2.0, Color32::from_rgb(22, 18, 15));
        painter.rect_stroke(r, 2.0, Stroke::new(1.0, muted), egui::StrokeKind::Inside);
        painter.text(r.center(), egui::Align2::CENTER_CENTER, glyph,
            FontId::proportional((bounds.width() * 0.014).clamp(13.0, 17.0)), pale);
    }
}

/// Preenche o espaço escuro central da arte com informação real do launcher.
fn paint_home_dashboard(
    ui: &egui::Ui,
    bounds: Rect,
    installed: bool,
    busy: bool,
    status: &str,
    progress: Option<&PatchProgress>,
    report: Option<&UpdateReport>,
) {
    let painter = ui.painter();
    let panel = shell_zone(bounds, 0.135, 0.205, 0.565, 0.545);
    let inset = panel.shrink(8.0);

    // Painel de obsidiana com filetes de bronze, sem substituir o artwork do usuário.
    painter.rect_filled(panel.expand(5.0), 3.0, Color32::from_rgba_unmultiplied(5, 4, 4, 232));
    painter.rect_stroke(
        panel,
        2.0,
        Stroke::new(3.0, Color32::from_rgb(76, 59, 42)),
        egui::StrokeKind::Inside,
    );
    painter.rect_stroke(
        panel.shrink(4.0),
        1.0,
        Stroke::new(1.0, Color32::from_rgb(153, 111, 66)),
        egui::StrokeKind::Inside,
    );
    painter.rect_filled(inset, 1.0, Color32::from_rgba_unmultiplied(13, 11, 10, 242));

    // Rebites e juntas de pedra nos quatro cantos do conteúdo.
    for (x, y) in [
        (panel.left() + 10.0, panel.top() + 10.0),
        (panel.right() - 10.0, panel.top() + 10.0),
        (panel.left() + 10.0, panel.bottom() - 10.0),
        (panel.right() - 10.0, panel.bottom() - 10.0),
    ] {
        painter.circle_filled(Pos2::new(x, y), 3.2, Color32::from_rgb(174, 126, 73));
        painter.circle_stroke(Pos2::new(x, y), 5.2, Stroke::new(1.0, Color32::from_rgb(52, 43, 34)));
    }

    let gold = Color32::from_rgb(207, 164, 105);
    let pale = Color32::from_rgb(226, 213, 190);
    let muted = Color32::from_rgb(143, 128, 108);
    let x = inset.left() + 24.0;
    let right = inset.right() - 24.0;
    let width = right - x;

    painter.text(
        Pos2::new(x, inset.top() + 22.0),
        egui::Align2::LEFT_CENTER,
        "SALA DE LANÇAMENTO",
        FontId::proportional((bounds.width() * 0.019).clamp(16.0, 25.0)),
        gold,
    );
    painter.text(
        Pos2::new(x, inset.top() + 47.0),
        egui::Align2::LEFT_CENTER,
        "ASHEN FALL  /  CLIENTE DE JOGO",
        FontId::proportional((bounds.width() * 0.009).clamp(9.0, 12.0)),
        muted,
    );
    let status_text = if busy {
        "PROCESSANDO"
    } else if installed {
        "INSTALAÇÃO LOCAL DETECTADA"
    } else {
        "CONFIGURAÇÃO NECESSÁRIA"
    };
    let pill_width = (bounds.width() * 0.17).clamp(140.0, 205.0);
    let pill = Rect::from_min_size(
        Pos2::new(right - pill_width, inset.top() + 15.0),
        Vec2::new(pill_width, 28.0),
    );
    painter.rect_filled(pill, 3.0, Color32::from_rgb(37, 29, 21));
    painter.rect_stroke(pill, 3.0, Stroke::new(1.0, gold), egui::StrokeKind::Inside);
    painter.text(pill.center(), egui::Align2::CENTER_CENTER, status_text,
        FontId::proportional((bounds.width() * 0.0078).clamp(9.0, 11.0)), gold);

    let line_y = inset.top() + 66.0;
    painter.line_segment(
        [Pos2::new(x, line_y), Pos2::new(right, line_y)],
        Stroke::new(1.0, Color32::from_rgb(83, 64, 46)),
    );

    let gap = 10.0;
    let card_width = (width - gap * 2.0) / 3.0;
    let card_top = line_y + 14.0;
    let card_height = (inset.height() * 0.33).clamp(68.0, 92.0);
    let cards = [
        (
            "JOGO LOCAL",
            if installed { "PRONTO" } else { "NÃO CONFIGURADO" },
            if installed { "O executável local foi detectado." } else { "Defina a pasta nas configurações." },
        ),
        (
            "ATUALIZAÇÃO",
            if busy { "EM ANDAMENTO" } else if report.is_some_and(|r| r.changed_files > 0) { "DISPONÍVEL" } else if report.is_some() { "VERIFICADA" } else { "NÃO VERIFICADA" },
            if busy { "Recebendo e aplicando arquivos." } else if report.is_some_and(|r| r.changed_files > 0) { "Há arquivos novos para instalar." } else if report.is_some() { "Nenhuma alteração pendente." } else { "Use VERIFICAR para consultar." },
        ),
        (
            "MODO OFFLINE",
            "DISPONÍVEL",
            "O jogo local não depende do servidor.",
        ),
    ];

    for (i, (heading, value, description)) in cards.iter().enumerate() {
        let left = x + i as f32 * (card_width + gap);
        let card = Rect::from_min_size(Pos2::new(left, card_top), Vec2::new(card_width, card_height));
        painter.rect_filled(card, 2.0, Color32::from_rgb(24, 20, 17));
        painter.rect_stroke(card, 2.0, Stroke::new(1.0, Color32::from_rgb(80, 63, 45)), egui::StrokeKind::Inside);
        painter.text(
            Pos2::new(card.left() + 10.0, card.top() + 13.0),
            egui::Align2::LEFT_CENTER,
            *heading,
            FontId::proportional((bounds.width() * 0.0078).clamp(9.0, 11.0)),
            muted,
        );
        painter.text(
            Pos2::new(card.left() + 10.0, card.top() + 34.0),
            egui::Align2::LEFT_CENTER,
            *value,
            FontId::proportional((bounds.width() * 0.011).clamp(11.0, 15.0)),
            if i == 0 && !installed { pale } else { gold },
        );
        painter.text(
            Rect::from_min_max(
                Pos2::new(card.left() + 10.0, card.top() + 47.0),
                Pos2::new(card.right() - 8.0, card.bottom() - 5.0),
            ),
            egui::Align2::LEFT_TOP,
            *description,
            FontId::proportional((bounds.width() * 0.0067).clamp(8.0, 10.0)),
            muted,
        );
    }

    let detail_top = card_top + card_height + 16.0;
    painter.text(
        Pos2::new(x, detail_top + 8.0),
        egui::Align2::LEFT_CENTER,
        "ESTADO DO CLIENTE",
        FontId::proportional((bounds.width() * 0.0085).clamp(10.0, 12.0)),
        gold,
    );
    let detail = if !status.trim().is_empty() { status } else if installed { "Instalação pronta para iniciar." } else { "Configure a pasta do jogo pela engrenagem." };
    painter.text(
        Rect::from_min_max(
            Pos2::new(x, detail_top + 24.0),
            Pos2::new(right, inset.bottom() - 10.0),
        ),
        egui::Align2::LEFT_TOP,
        detail,
        FontId::proportional((bounds.width() * 0.008).clamp(9.0, 12.0)),
        pale,
    );

    if let Some(p) = progress {
        if p.total_compressed_bytes > 0 {
            let ratio = (p.received_bytes as f32 / p.total_compressed_bytes as f32).clamp(0.0, 1.0);
            let bar = Rect::from_min_size(
                Pos2::new(x, inset.bottom() - 28.0),
                Vec2::new(width, 7.0),
            );
            painter.rect_filled(bar, 1.0, Color32::from_rgb(38, 31, 25));
            let filled = Rect::from_min_max(bar.left_top(), Pos2::new(bar.left() + bar.width() * ratio, bar.bottom()));
            painter.rect_filled(filled, 1.0, Color32::from_rgb(175, 105, 48));
            painter.text(
                Pos2::new(right, bar.top() - 6.0),
                egui::Align2::RIGHT_BOTTOM,
                format!("DOWNLOAD  {:.0}%", ratio * 100.0),
                FontId::proportional((bounds.width() * 0.007).clamp(8.0, 10.0)),
                gold,
            );
        }
    }
}

/// Hotspot expresso em coordenadas proporcionais à arte final 2048×1143.
fn shell_zone(bounds: Rect, x: f32, y: f32, width: f32, height: f32) -> Rect {
    Rect::from_min_max(
        Pos2::new(bounds.left() + bounds.width() * x, bounds.top() + bounds.height() * y),
        Pos2::new(bounds.left() + bounds.width() * (x + width), bounds.top() + bounds.height() * (y + height)),
    )
}

fn load_shell(ctx: &egui::Context) -> egui::TextureHandle {
    let bytes = include_bytes!("../assets/ashen-fall-shell.jpg");
    let decoded = image::load_from_memory(bytes)
        .expect("A arte da interface ASHEN FALL está inválida")
        .to_rgba8();
    let size = [decoded.width() as usize, decoded.height() as usize];
    let image = egui::ColorImage::from_rgba_unmultiplied(size, decoded.as_raw());
    ctx.load_texture("ashen-fall-user-shell", image, egui::TextureOptions::LINEAR)
}

/// O preenchimento usa as chamas já presentes na própria arte enviada.
/// O recorte é reaproveitado como sprite e se desloca durante o download.
fn paint_asset_progress(
    ui: &egui::Ui,
    bounds: Rect,
    _texture: egui::TextureId,
    busy: bool,
    progress: Option<&PatchProgress>,
    installed: bool,
    report: Option<&UpdateReport>,
) {
    let painter = ui.painter();
    let bar = shell_zone(bounds, 0.105, 0.91, 0.62, 0.025);
    painter.rect_filled(bar, 2.0, Color32::from_rgb(27, 22, 18));
    painter.rect_stroke(
        bar,
        2.0,
        Stroke::new(1.0, Color32::from_rgb(117, 83, 48)),
        egui::StrokeKind::Inside,
    );

    let fraction = progress.and_then(|p| {
        (p.total_compressed_bytes > 0)
            .then_some((p.received_bytes as f32 / p.total_compressed_bytes as f32).clamp(0.0, 1.0))
    });
    let amount = fraction.unwrap_or_else(|| {
        if busy { ((ui.ctx().input(|i| i.time) * 0.18).sin() as f32 * 0.5 + 0.5) * 0.35 } else { 0.0 }
    });
    if amount > 0.0 {
        let fill = Rect::from_min_max(
            bar.left_top(),
            Pos2::new(bar.left() + bar.width() * amount, bar.bottom()),
        );
        painter.rect_filled(fill, 2.0, Color32::from_rgb(177, 91, 37));
        let gleam_x = fill.right() - 2.0;
        painter.line_segment(
            [Pos2::new(gleam_x, fill.top() + 1.0), Pos2::new(gleam_x, fill.bottom() - 1.0)],
            Stroke::new(1.0, Color32::from_rgb(244, 174, 91)),
        );
    }

    let caption = if busy {
        fraction.map(|p| format!("ATUALIZANDO · {:.0}%", p * 100.0))
            .unwrap_or_else(|| "VERIFICANDO / PREPARANDO ATUALIZAÇÃO".to_owned())
    } else if report.is_some_and(|r| r.changed_files > 0) {
        "ATUALIZAÇÃO DISPONÍVEL · USE VERIFICAR".to_owned()
    } else if installed {
        "CLIENTE LOCAL PRONTO".to_owned()
    } else {
        "CONFIGURE A PASTA DO JOGO NAS OPÇÕES".to_owned()
    };
    painter.text(
        Pos2::new(bar.center().x, bar.top() - 7.0),
        egui::Align2::CENTER_BOTTOM,
        caption,
        FontId::proportional((bounds.width() * 0.008).clamp(9.0, 12.0)),
        Color32::from_rgb(217, 181, 132),
    );
}

fn title_control(ui: &mut egui::Ui, glyph: &str, fill: Color32) -> bool {
    ui.add_sized(
        Vec2::new(32.0, 30.0),
        egui::Button::new(RichText::new(glyph).size(15.0).color(Color32::from_rgb(195, 180, 154)))
            .fill(fill)
            .stroke(Stroke::new(1.0, Color32::from_rgb(62, 51, 38))),
    ).clicked()
}

fn configure_theme(ctx: &egui::Context) {
    let mut style = (*ctx.global_style()).clone();
    style.spacing.item_spacing = Vec2::new(9.0, 8.0);
    style.spacing.button_padding = Vec2::new(12.0, 8.0);
    style.visuals = egui::Visuals::dark();
    style.visuals.override_text_color = Some(Color32::from_rgb(195, 181, 154));
    style.visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(20, 17, 14);
    style.visuals.widgets.inactive.bg_fill = Color32::from_rgb(35, 30, 24);
    style.visuals.widgets.hovered.bg_fill = Color32::from_rgb(58, 45, 30);
    style.visuals.widgets.active.bg_fill = Color32::from_rgb(78, 57, 33);
    style.visuals.widgets.inactive.fg_stroke.color = Color32::from_rgb(187, 169, 137);
    style.visuals.widgets.hovered.fg_stroke.color = Color32::from_rgb(230, 210, 174);
    style.visuals.selection.bg_fill = Color32::from_rgb(113, 82, 45);
    ctx.set_global_style(style);
}

fn section_header(ui: &mut egui::Ui, kicker: &str, title: &str) {
    ui.add_space(34.0);
    ui.label(RichText::new(kicker).size(10.0).color(Color32::from_rgb(157, 126, 78)));
    ui.add_space(8.0);
    ui.heading(RichText::new(title).size(27.0).strong().color(Color32::from_rgb(207, 188, 151)));
    ui.painter().line_segment(
        [ui.min_rect().left_bottom(), ui.min_rect().left_bottom() + Vec2::new(200.0, 0.0)],
        Stroke::new(1.0, Color32::from_rgb(113, 86, 53)),
    );
}

fn framed_panel(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(Color32::from_rgb(20, 17, 14))
        .stroke(Stroke::new(1.0, Color32::from_rgb(81, 64, 43)))
        .inner_margin(egui::Margin::same(20))
        .show(ui, |ui| add_contents(ui));
}

fn paint_architectural_border(ui: &egui::Ui) {
    // Moldura de alvenaria: blocos de pedra escura, juntas profundas e
    // chanfros em bronze envelhecido. Desenhada sobre a área útil do launcher.
    let rect = ui.max_rect();
    let painter = ui.painter();
    let stone_dark = Color32::from_rgb(25, 23, 21);
    let stone_mid = Color32::from_rgb(48, 44, 39);
    let stone_light = Color32::from_rgb(69, 62, 53);
    let mortar = Color32::from_rgb(10, 9, 8);
    let bronze = Color32::from_rgb(126, 94, 56);
    let bronze_shadow = Color32::from_rgb(31, 24, 18);
    let thickness = 23.0;
    let inset = 2.0;

    // Não preencher o retângulo inteiro aqui: esta função é chamada DEPOIS
    // das views. Um fill opaco neste ponto cobre todos os widgets e deixa
    // somente uma tela preta. A view já desenhou seu próprio fundo; aqui
    // pintamos exclusivamente a moldura periférica.
    let inner = rect.shrink(thickness);
    painter.rect_stroke(
        inner.shrink(2.0),
        0.0,
        Stroke::new(2.0, bronze_shadow),
        egui::StrokeKind::Inside,
    );
    painter.rect_stroke(
        inner.shrink(4.0),
        0.0,
        Stroke::new(1.0, bronze),
        egui::StrokeKind::Inside,
    );

    // Fiadas horizontais com juntas alternadas, como blocos de cantaria.
    let mut x = rect.left() + thickness;
    let mut index = 0usize;
    while x < rect.right() - thickness {
        let width = [66.0, 82.0, 72.0, 91.0][index % 4];
        let top = Rect::from_min_max(
            Pos2::new(x, rect.top() + inset),
            Pos2::new((x + width).min(rect.right() - thickness), rect.top() + thickness - 2.0),
        );
        let bottom = Rect::from_min_max(
            Pos2::new(x, rect.bottom() - thickness + 2.0),
            Pos2::new((x + width).min(rect.right() - thickness), rect.bottom() - inset),
        );
        for (block, shade) in [(top, stone_mid), (bottom, stone_dark)] {
            painter.rect_filled(block, 2.0, shade);
            painter.line_segment(
                [block.left_top() + Vec2::new(3.0, 2.0), block.right_top() + Vec2::new(-3.0, 2.0)],
                Stroke::new(1.0, stone_light),
            );
            painter.line_segment(
                [block.left_bottom(), block.right_bottom()],
                Stroke::new(1.0, mortar),
            );
        }
        x += width + 3.0;
        index += 1;
    }

    // Colunas laterais de pedra, com juntas em alturas desencontradas.
    let mut y = rect.top() + thickness;
    let mut row = 0usize;
    while y < rect.bottom() - thickness {
        let height = [58.0, 74.0, 63.0, 81.0][row % 4];
        for (left, right) in [
            (
                Rect::from_min_max(
                    Pos2::new(rect.left() + inset, y),
                    Pos2::new(rect.left() + thickness - 2.0, (y + height).min(rect.bottom() - thickness)),
                ),
                Rect::from_min_max(
                    Pos2::new(rect.right() - thickness + 2.0, y),
                    Pos2::new(rect.right() - inset, (y + height).min(rect.bottom() - thickness)),
                ),
            ),
        ] {
            for (block, shade) in [(left, stone_dark), (right, stone_mid)] {
                painter.rect_filled(block, 2.0, shade);
                painter.line_segment(
                    [block.left_top() + Vec2::new(2.0, 3.0), block.left_bottom() + Vec2::new(2.0, -3.0)],
                    Stroke::new(1.0, stone_light),
                );
                painter.line_segment(
                    [block.right_top(), block.right_bottom()],
                    Stroke::new(1.0, mortar),
                );
            }
        }
        y += height + 3.0;
        row += 1;
    }

    // Cunhais reforçados: placas maiores e rebites discretos.
    for corner in [
        Rect::from_min_size(rect.left_top(), Vec2::splat(thickness + 2.0)),
        Rect::from_min_size(rect.right_top() - Vec2::new(thickness + 2.0, 0.0), Vec2::splat(thickness + 2.0)),
        Rect::from_min_size(rect.left_bottom() - Vec2::new(0.0, thickness + 2.0), Vec2::splat(thickness + 2.0)),
        Rect::from_min_size(rect.right_bottom() - Vec2::splat(thickness + 2.0), Vec2::splat(thickness + 2.0)),
    ] {
        painter.rect_filled(corner, 2.0, stone_mid);
        painter.rect_stroke(corner.shrink(3.0), 1.0, Stroke::new(1.5, bronze), egui::StrokeKind::Inside);
        for point in [
            corner.left_top() + Vec2::splat(6.0),
            corner.right_top() + Vec2::new(-6.0, 6.0),
            corner.left_bottom() + Vec2::new(6.0, -6.0),
            corner.right_bottom() - Vec2::splat(6.0),
        ] {
            painter.circle_filled(point, 1.7, bronze);
            painter.circle_stroke(point, 2.8, Stroke::new(0.7, bronze_shadow));
        }
    }
}

fn paint_hero(ui: &egui::Ui, rect: Rect, embers: bool) {
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, Color32::from_rgb(10, 9, 8));
    let center = Pos2::new(rect.right() - rect.width() * 0.22, rect.center().y - 8.0);
    for radius in [250.0, 210.0, 165.0, 118.0] {
        painter.circle_stroke(center, radius, Stroke::new(1.0, Color32::from_rgba_unmultiplied(112, 82, 48, 22)));
    }
    let peak = Pos2::new(center.x, rect.top() + 38.0);
    let left = Pos2::new(center.x - 185.0, rect.bottom() - 20.0);
    let right = Pos2::new(center.x + 185.0, rect.bottom() - 20.0);
    painter.line_segment([peak, left], Stroke::new(2.0, Color32::from_rgba_unmultiplied(125, 95, 59, 35)));
    painter.line_segment([peak, right], Stroke::new(2.0, Color32::from_rgba_unmultiplied(125, 95, 59, 35)));
    painter.line_segment([left, right], Stroke::new(1.0, Color32::from_rgba_unmultiplied(125, 95, 59, 22)));

    let time = ui.ctx().input(|input| input.time);
    if embers {
        for index in 0..11 {
            let phase = time * (0.16 + index as f64 * 0.013) + index as f64 * 0.71;
            let x = center.x + (phase.sin() as f32) * (60.0 + (index % 4) as f32 * 34.0);
            let y = rect.bottom() - ((time * (11.0 + index as f64) + index as f64 * 31.0) % rect.height() as f64) as f32;
            painter.circle_filled(
                Pos2::new(x, y),
                1.0 + (index % 2) as f32 * 0.5,
                Color32::from_rgba_unmultiplied(182, 126, 66, 80),
            );
        }
    }
}

fn load_official_logo(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let candidates = [
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/ashen-fall-logo.png"),
        PathBuf::from("assets/ashen-fall-logo.png"),
    ];
    let bytes = candidates.iter().find_map(|path| std::fs::read(path).ok())?;
    let decoded = image::load_from_memory(&bytes).ok()?.to_rgba8();
    let size = [decoded.width() as usize, decoded.height() as usize];
    let color_image = egui::ColorImage::from_rgba_unmultiplied(size, decoded.as_raw());
    Some(ctx.load_texture("official-ashen-fall-logo", color_image, egui::TextureOptions::LINEAR))
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}
