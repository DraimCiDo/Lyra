pub(super) mod appearance;
mod transcript;

use super::migration::ImportBundle;
use super::workflow::Workflow;
use super::{TaskReport, TaskRequest, TaskState, TaskStore, Verification, cli::LocalModel};
use crate::{
    desktop::{diff, icons::Icon},
    executor, inference,
    model_gateway::{Message, Role},
};
use appearance::{ACCENT, Appearance, ERROR, MUTED, SUCCESS, WARNING};
use eframe::egui::{self, RichText};
use std::{
    collections::BTreeMap,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const STARTUP: Duration = Duration::from_millis(900);
const STARTUP_STILL: Duration = Duration::from_millis(420);
const TRANSITION: Duration = Duration::from_millis(180);

pub fn launch(smoke: bool, hub: Option<PathBuf>) -> eframe::Result {
    let rendered = Arc::new(AtomicBool::new(false));
    let frame = Arc::clone(&rendered);
    let appearance = if smoke {
        Appearance::default()
    } else {
        data_folder()
            .ok()
            .map(|folder| Appearance::load(&folder))
            .unwrap_or_default()
    };
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1120.0, 780.0])
        .with_min_inner_size([760.0, 580.0])
        .with_transparent(appearance.transparent_window);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(appearance::LOGO) {
        viewport = viewport.with_icon(icon);
    }
    eframe::run_native(
        "Lyra v2",
        eframe::NativeOptions {
            viewport,
            #[cfg(not(windows))]
            renderer: eframe::Renderer::Glow,
            #[cfg(windows)]
            renderer: eframe::Renderer::Wgpu,
            #[cfg(windows)]
            wgpu_options: windows_presentation(appearance.transparent_window),
            ..Default::default()
        },
        Box::new(move |context| {
            egui_extras::install_image_loaders(&context.egui_ctx);
            appearance::configure(&context.egui_ctx, appearance.reduce_motion);
            Ok(Box::new(Desktop::new(
                smoke.then_some(frame),
                appearance,
                hub,
            )))
        }),
    )?;
    if smoke && !rendered.load(Ordering::Relaxed) {
        return Err(eframe::Error::AppCreation(Box::new(io::Error::other(
            "Lyra v2 startup and workspace views did not render",
        ))));
    }
    Ok(())
}

#[cfg(windows)]
fn windows_presentation(transparent: bool) -> eframe::WgpuConfiguration {
    let mut options = eframe::WgpuConfiguration::default();
    if transparent && let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_setup {
        // The HWND swap chain exposes only opaque alpha. DirectComposition supports
        // premultiplied alpha through the same DX12 renderer.
        setup
            .instance_descriptor
            .backend_options
            .dx12
            .presentation_system = wgpu::Dx12SwapchainKind::DxgiFromVisual;
    }
    options
}

enum Output {
    Progress(String),
    Task(PathBuf, Box<TaskReport>),
    ChatDelta(String),
    Chat(String),
    Web(super::web_search::Answer),
    Error(String),
    /// The pending chat turn does not fit. Return the whole turn to the composer.
    Rejected(String),
}

struct ChatWriter<'a> {
    sender: &'a mpsc::Sender<Output>,
    content: String,
}

impl Write for ChatWriter<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let text = std::str::from_utf8(data).map_err(io::Error::other)?;
        if !text.is_empty() {
            self.content.push_str(text);
            let _ = self.sender.send(Output::ChatDelta(text.to_owned()));
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Worker {
    cancel: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum Screen {
    #[default]
    Work,
    Chat,
    Agents,
}

impl Screen {
    fn label(self) -> &'static str {
        match self {
            Self::Work => "Work",
            Self::Chat => "Chat",
            Self::Agents => "Agents",
        }
    }
}

struct Desktop {
    model: Option<PathBuf>,
    repo: Option<PathBuf>,
    checker: Option<PathBuf>,
    state_folder: Option<PathBuf>,
    report: Option<Box<TaskReport>>,
    diff_rows: BTreeMap<usize, Vec<(diff::Tag, String)>>,
    messages: Vec<Message>,
    chat_preview: String,
    activity: Option<transcript::Activity>,
    chat_activity: BTreeMap<usize, transcript::Activity>,
    work_activity: Option<transcript::Activity>,
    web_search: super::web_search::Mode,
    web_sources: BTreeMap<usize, Vec<super::web_search::Source>>,
    import_preview: Option<ImportBundle>,
    imported: Option<ImportBundle>,
    task_draft: String,
    chat_draft: String,
    hub_draft: String,
    status: String,
    status_error: bool,
    screen: Screen,
    screen_entered: Instant,
    appearance: Appearance,
    transparent_window: bool,
    splash_started: Option<Instant>,
    splash_finished: bool,
    pending_hub: Option<PathBuf>,
    settings_open: bool,
    hub: super::hub::desktop::HubView,
    reviewer: bool,
    work_workflow: Option<Workflow>,
    /// Requested context window; `None` picks the model's trained window up to 8192.
    context: Option<u32>,
    gpu_layers: u32,
    smoke: Option<Arc<AtomicBool>>,
    smoke_step: u8,
    worker: Option<Worker>,
    events: Option<mpsc::Receiver<Output>>,
}

fn data_folder() -> io::Result<PathBuf> {
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA");
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_DATA_HOME").or_else(|| {
        std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join(".local/share").into_os_string())
    });
    let mut path =
        PathBuf::from(base.ok_or_else(|| io::Error::other("App data location unavailable"))?);
    path.push("lyra-v2");
    Ok(path)
}

fn new_task_folder() -> io::Result<PathBuf> {
    let path = data_folder()?.join("tasks");
    std::fs::create_dir_all(&path)?;
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    Ok(path.join(format!("{}-{}", timestamp.as_nanos(), std::process::id())))
}

fn short_path(path: Option<&Path>) -> String {
    path.map_or_else(
        || "Choose…".into(),
        |path| {
            let name = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy();
            let mut characters = name.chars();
            let mut label: String = characters.by_ref().take(36).collect();
            if characters.next().is_some() {
                label.push('…');
            }
            label
        },
    )
}

fn choose_path(ui: &mut egui::Ui, label: &str, path: Option<&Path>) -> bool {
    let response = ui.button(format!("{label}  ·  {}", short_path(path)));
    if let Some(path) = path {
        response.on_hover_text(path.display().to_string()).clicked()
    } else {
        response.clicked()
    }
}

impl Desktop {
    fn new(smoke: Option<Arc<AtomicBool>>, appearance: Appearance, hub: Option<PathBuf>) -> Self {
        Self {
            model: None,
            repo: None,
            checker: None,
            state_folder: None,
            report: None,
            diff_rows: BTreeMap::new(),
            messages: Vec::new(),
            chat_preview: String::new(),
            activity: None,
            chat_activity: BTreeMap::new(),
            work_activity: None,
            web_search: super::web_search::Mode::default(),
            web_sources: BTreeMap::new(),
            import_preview: None,
            imported: None,
            task_draft: String::new(),
            chat_draft: String::new(),
            hub_draft: String::new(),
            status: String::new(),
            status_error: false,
            screen: if hub.is_some() {
                Screen::Agents
            } else {
                Screen::Work
            },
            screen_entered: Instant::now(),
            appearance,
            transparent_window: appearance.transparent_window,
            splash_started: None,
            splash_finished: false,
            pending_hub: hub,
            settings_open: false,
            hub: Default::default(),
            reviewer: false,
            work_workflow: None,
            context: None,
            gpu_layers: 0,
            smoke,
            smoke_step: 0,
            worker: None,
            events: None,
        }
    }

    fn start(
        &mut self,
        work: impl FnOnce(&AtomicBool, &mpsc::Sender<Output>) -> io::Result<()> + Send + 'static,
    ) {
        self.activity = Some(transcript::Activity::new());
        self.status = "Starting…".into();
        self.status_error = false;
        let (send, receive) = mpsc::channel();
        self.events = Some(receive);
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let thread = thread::spawn(move || {
            if let Err(error) = work(&flag, &send) {
                let _ = send.send(Output::Error(error.to_string()));
            }
        });
        self.worker = Some(Worker { cancel, thread });
    }

    fn collect(&mut self) {
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.thread.is_finished())
            && let Some(worker) = self.worker.take()
            && worker.thread.join().is_err()
        {
            if let Some(activity) = &mut self.activity {
                activity.fail("The worker stopped unexpectedly");
                activity.finish();
            }
            self.status = "The task worker stopped unexpectedly.".into();
            self.status_error = true;
        }
        let outputs: Vec<_> = self
            .events
            .as_ref()
            .map(|receiver| receiver.try_iter().collect())
            .unwrap_or_default();
        {
            for output in outputs {
                match output {
                    Output::Progress(status) => {
                        if let Some(activity) = &mut self.activity {
                            activity.record(&status);
                        }
                        self.status = status;
                        self.status_error = false;
                    }
                    Output::Error(status) => {
                        if let Some(activity) = &mut self.activity {
                            activity.fail(&status);
                            activity.finish();
                        }
                        self.status = status;
                        self.status_error = true;
                    }
                    Output::Rejected(reason) => {
                        if let Some(activity) = &mut self.activity {
                            activity.fail(&reason);
                            activity.finish();
                        }
                        // The last user row may combine a previous unanswered
                        // message with the new draft. Keep both editable on retry.
                        if self
                            .messages
                            .last()
                            .is_some_and(|message| message.role == Role::User)
                            && let Some(message) = self.messages.pop()
                        {
                            self.chat_draft = message.content;
                        }
                        self.status = reason;
                        self.status_error = true;
                    }
                    Output::ChatDelta(text) => {
                        self.chat_preview.push_str(&text);
                        self.status.clear();
                    }
                    Output::Web(answer) => {
                        self.save_chat_activity();
                        self.web_sources.insert(self.messages.len(), answer.sources);
                        self.messages.push(Message {
                            role: Role::Assistant,
                            content: answer.text,
                        });
                        self.status.clear();
                    }
                    Output::Chat(content) => {
                        self.save_chat_activity();
                        self.chat_preview.clear();
                        self.messages.push(Message {
                            role: Role::Assistant,
                            content,
                        });
                        self.status.clear();
                    }
                    Output::Task(folder, report) => {
                        if let Some(mut activity) = self.activity.take() {
                            match &report.verification {
                                Verification::Passed { .. } => {
                                    activity.record("Configured verification passed")
                                }
                                Verification::Failed { .. } => {
                                    activity.fail("Configured verification failed")
                                }
                                Verification::Skipped => {
                                    activity.record("Verification skipped (no configured check)")
                                }
                                Verification::Unavailable { message } => activity.fail(message),
                            }
                            if report.state == TaskState::Applied {
                                activity.record(&format!(
                                    "Applied changes to {} file(s)",
                                    report.proposals.len()
                                ));
                            }
                            if matches!(report.state, TaskState::Failed | TaskState::Cancelled) {
                                activity.fail(&report.summary);
                            }
                            activity.finish();
                            self.work_activity = Some(activity);
                        }
                        self.status.clear();
                        self.status_error = false;
                        self.state_folder = Some(folder);
                        self.report = Some(report);
                        self.diff_rows.clear();
                    }
                }
            }
        }
    }

    fn save_chat_activity(&mut self) {
        if let Some(mut activity) = self.activity.take() {
            activity.finish();
            self.chat_activity.insert(self.messages.len(), activity);
        }
    }

    fn model_args(&self) -> Option<inference::GenerateArgs> {
        let model = self.model.clone()?;
        let trained = crate::resources::gguf_context_length(&model).ok().flatten();
        let context = fit_context(self.context, trained);
        Some(
            LocalModel {
                model,
                context,
                max_tokens: (context / 4).min(1024),
                threads: inference::default_threads(),
                gpu_layers: self.gpu_layers,
                // A CPU task can take much longer than a chat answer; Cancel stays available.
                timeout_secs: 3600,
            }
            .inference_args(),
        )
    }

    fn append_chat_draft(&mut self, draft: String) {
        match self.messages.last_mut() {
            // An unanswered question (cancelled or failed send) stays part of the next
            // turn instead of silently disappearing from the conversation.
            Some(last) if last.role == Role::User => {
                last.content = format!("{}\n\n{draft}", last.content);
            }
            _ => self.messages.push(Message {
                role: Role::User,
                content: draft,
            }),
        }
    }

    /// Consumed by a new local run or resume; never read from a checkpoint.
    fn take_work_guidance(&mut self) -> io::Result<Option<String>> {
        self.work_workflow
            .take()
            .map(Workflow::guidance)
            .transpose()
    }

    fn submit(&mut self) {
        let Some(model) = self.model_args() else {
            return;
        };
        if self.screen == Screen::Chat {
            self.chat_preview.clear();
            let draft = std::mem::take(&mut self.chat_draft);
            let search_question = draft.clone();
            let previous_sources = self
                .messages
                .len()
                .checked_sub(1)
                .and_then(|index| self.web_sources.get(&index))
                .cloned()
                .unwrap_or_default();
            self.append_chat_draft(draft);
            let window = &self.messages[self.messages.len().saturating_sub(64)..];
            // Strict chat templates expect a user turn first.
            let first = window
                .iter()
                .position(|message| message.role == Role::User)
                .unwrap_or(0);
            let messages = window[first..].to_vec();
            let mode = self.web_search;
            self.start(move |cancel, send| {
                run_chat(
                    &model,
                    &messages,
                    &search_question,
                    &previous_sources,
                    mode,
                    cancel,
                    send,
                )
            });
        } else if self.screen == Screen::Work
            && let Some(repo) = self.repo.clone()
        {
            let guidance = match self.take_work_guidance() {
                Ok(guidance) => guidance,
                Err(error) => {
                    self.show_error(error);
                    return;
                }
            };
            let task = self.task_draft.clone();
            let check = self.checker.clone();
            let reviewer = self.reviewer;
            self.report = None;
            self.diff_rows.clear();
            self.state_folder = None;
            self.start(move |cancel, send| {
                let mut report = new_work_report(repo, task, check.as_deref(), reviewer)?;
                let folder = new_task_folder()?;
                let store = TaskStore::create(&folder, &report)?;
                run_task(
                    &model,
                    cancel,
                    send,
                    folder,
                    store,
                    &mut report,
                    guidance.as_deref(),
                )
            });
        }
    }

    fn open_state(&mut self, folder: PathBuf) {
        match TaskStore::open(&folder).and_then(|store| store.load()) {
            Ok(report) => {
                self.status.clear();
                self.status_error = false;
                self.repo = Some(report.request.repo.clone());
                self.report = Some(Box::new(report));
                self.diff_rows.clear();
                self.state_folder = Some(folder);
                self.work_workflow = None;
            }
            Err(error) => self.show_error(error),
        }
    }

    fn resume(&mut self) {
        if self.screen == Screen::Work
            && let (Some(model), Some(folder)) = (self.model_args(), self.state_folder.clone())
        {
            let guidance = match self.take_work_guidance() {
                Ok(guidance) => guidance,
                Err(error) => {
                    self.show_error(error);
                    return;
                }
            };
            self.start(move |cancel, send| {
                let store = TaskStore::open(&folder)?;
                let mut report = store.load()?;
                run_task(
                    &model,
                    cancel,
                    send,
                    folder,
                    store,
                    &mut report,
                    guidance.as_deref(),
                )
            });
        }
    }

    fn apply(&mut self) {
        if let Some(folder) = self.state_folder.clone() {
            self.start(move |_, send| {
                let report = TaskStore::open(&folder)?.apply()?;
                let _ = send.send(Output::Task(folder, Box::new(report)));
                Ok(())
            });
        }
    }

    fn show_error(&mut self, error: impl std::fmt::Display) {
        self.status = error.to_string();
        self.status_error = true;
    }

    fn select_screen(&mut self, screen: Screen) {
        if self.screen != screen {
            self.screen = screen;
            self.screen_entered = Instant::now();
            self.status.clear();
            if screen == Screen::Agents {
                self.hub.refresh();
            }
        }
    }

    fn choose_model(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("GGUF model", &["gguf"])
            .pick_file()
        {
            self.model = Some(path);
        }
    }

    fn choose_project(&mut self) {
        if let Some(path) = rfd::FileDialog::new().pick_folder() {
            self.repo = Some(path);
        }
    }

    fn choose_check(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("JSON config", &["json"])
            .pick_file()
        {
            self.checker = Some(path);
        }
    }

    fn import_controls(&mut self, ui: &mut egui::Ui) {
        if ui.button("Import v1 data").clicked()
            && let Some(source) = rfd::FileDialog::new().pick_folder()
        {
            match ImportBundle::preview(&source) {
                Ok(preview) => self.import_preview = Some(preview),
                Err(error) => self.show_error(error),
            }
        }
        if self.imported.is_none()
            && ui.button("Open imported data").clicked()
            && let Some(path) = rfd::FileDialog::new()
                .add_filter("Lyra import", &["json"])
                .pick_file()
        {
            match ImportBundle::load(&path) {
                Ok(import) => self.imported = Some(import),
                Err(error) => self.show_error(error),
            }
        }
        if let Some(preview) = &self.import_preview {
            let settings = if preview.preferences.is_some() {
                "Model and project settings available"
            } else {
                "No settings available"
            };
            ui.label(format!(
                "{settings} · {} conversations",
                preview.conversations.len()
            ));
            for observation in &preview.observations {
                ui.label(observation);
            }
            if ui.button("Save v2 import").clicked() {
                let mut dialog = rfd::FileDialog::new()
                    .set_file_name("lyra-v1-import.json")
                    .add_filter("Lyra import", &["json"]);
                if let Ok(folder) = data_folder() {
                    if let Err(error) = std::fs::create_dir_all(&folder) {
                        self.show_error(error);
                        return;
                    }
                    dialog = dialog.set_directory(folder);
                }
                if let Some(path) = dialog.save_file() {
                    match preview.install(&path) {
                        Ok(()) => self.imported = self.import_preview.take(),
                        Err(error) => self.show_error(error),
                    }
                }
            }
            if ui.button("Dismiss preview").clicked() {
                self.import_preview = None;
            }
        }
        if let Some(imported) = &self.imported {
            if let Some(settings) = &imported.preferences
                && ui.button("Use imported model and project").clicked()
            {
                // Only fill what the import has; never clear a choice already made.
                if settings.model.is_some() {
                    self.model.clone_from(&settings.model);
                }
                if settings.project.is_some() {
                    self.repo.clone_from(&settings.project);
                }
            }
            if self.screen == Screen::Chat && !imported.conversations.is_empty() {
                ui.menu_button("Imported conversations", |ui| {
                    for (index, messages) in imported.conversations.iter().enumerate() {
                        let title = messages
                            .iter()
                            .find(|message| message.role == Role::User)
                            .and_then(|message| message.content.lines().next())
                            .map(|line| line.chars().take(48).collect::<String>())
                            .unwrap_or_else(|| format!("Conversation {}", index + 1));
                        if ui.button(title).clicked() {
                            self.messages.clone_from(messages);
                            self.web_sources.clear();
                            self.chat_activity.clear();
                            self.activity = None;
                            self.chat_preview.clear();
                            ui.close();
                        }
                    }
                });
            }
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            appearance::logo(ui, 32.0);
            ui.label(RichText::new("Lyra").size(24.0).strong());
        });
        ui.add_space(26.0);
        for (screen, icon) in [
            (Screen::Work, Icon::Folder),
            (Screen::Chat, Icon::NewChat),
            (Screen::Agents, Icon::Workers),
        ] {
            let active = self.screen == screen;
            let button = egui::Button::image_and_text(
                icon.image(if active { ACCENT } else { MUTED }),
                RichText::new(screen.label()).strong(),
            )
            .selected(active)
            .min_size(egui::vec2(ui.available_width(), 40.0));
            if ui.add_enabled(self.worker.is_none(), button).clicked() {
                self.select_screen(screen);
            }
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            ui.label(RichText::new("Lyra v2").small().color(MUTED));
            if ui
                .add(egui::Button::image_and_text(
                    Icon::Settings.image(MUTED),
                    "Settings",
                ))
                .clicked()
            {
                self.settings_open = !self.settings_open;
            }
        });
    }

    fn settings(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            return;
        }
        let mut open = self.settings_open;
        egui::Window::new("Settings")
            .open(&mut open)
            .default_width(430.0)
            .resizable(false)
            .show(ctx, |ui| {
                ui.strong("Appearance");
                let motion = ui.checkbox(&mut self.appearance.reduce_motion, "Reduce motion");
                let transparency = ui.checkbox(
                    &mut self.appearance.transparent_window,
                    "Transparent window background",
                );
                appearance::muted(ui, "Window transparency takes effect after restart and depends on desktop support.");
                if motion.changed() {
                    appearance::configure(ctx, self.appearance.reduce_motion);
                }
                if (motion.changed() || transparency.changed())
                    && let Err(error) = data_folder().and_then(|folder| self.appearance.save(&folder))
                {
                    self.show_error(error);
                }
                ui.separator();
                ui.strong("Import from Lyra v1");
                ui.add_enabled_ui(self.worker.is_none(), |ui| self.import_controls(ui));
                if self.status_error {
                    ui.label(RichText::new(&self.status).color(ERROR));
                }
            });
        self.settings_open = open;
    }

    fn controls(&mut self, ui: &mut egui::Ui) {
        ui.heading(self.screen.label());
        ui.add_space(4.0);
        ui.add_enabled_ui(self.worker.is_none(), |ui| {
            ui.horizontal_wrapped(|ui| {
                if self.screen != Screen::Chat && choose_path(ui, "Project", self.repo.as_deref()) {
                    self.choose_project();
                }
                if choose_path(ui, "Model", self.model.as_deref())
                {
                    self.choose_model();
                }
                if self.screen == Screen::Work
                    && ui.button("Open saved task").clicked()
                    && let Some(folder) = rfd::FileDialog::new().pick_folder()
                {
                    self.open_state(folder);
                }
                if self.screen == Screen::Chat
                    && !self.messages.is_empty()
                    && ui.button("New chat").clicked()
                {
                    self.messages.clear();
                    self.web_sources.clear();
                    self.chat_activity.clear();
                    self.activity = None;
                    self.chat_preview.clear();
                    self.chat_draft.clear();
                    self.status.clear();
                }
            });
            if self.screen == Screen::Agents {
                ui.horizontal_wrapped(|ui| {
                    if choose_path(ui, "Check config", self.checker.as_deref()) {
                        self.choose_check();
                    }
                    self.hub
                        .controls(ui, self.repo.as_deref(), self.checker.as_deref());
                });
                return;
            }
            ui.horizontal_wrapped(|ui| {
                #[cfg(feature = "cuda")]
                self.gpu_control(ui);
                egui::ComboBox::from_id_salt("context")
                    .selected_text(match self.context {
                        None => "Context · Auto".to_owned(),
                        Some(value) => format!("Context · {value}"),
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.context, None, "Auto");
                        for value in [2048, 4096, 8192, 16384, 32768] {
                            ui.selectable_value(&mut self.context, Some(value), value.to_string());
                        }
                    })
                    .response
                    .on_hover_text("Limited to the model's trained window");
                if self.screen == Screen::Work {
                    if choose_path(ui, "Check config", self.checker.as_deref()) {
                        self.choose_check();
                    }
                    if self.checker.is_some() && ui.small_button("Clear check").clicked() {
                        self.checker = None;
                    }
                    ui.checkbox(&mut self.reviewer, "Reviewer").on_hover_text(
                        "Ask the model to review the proposed changes before verification",
                    );
                }
                if self.screen == Screen::Chat {
                    use super::web_search::Mode;
                    egui::ComboBox::from_id_salt("chat_web_mode")
                        .selected_text(self.web_search.label())
                        .show_ui(ui, |ui| {
                            for mode in [Mode::Auto, Mode::Always, Mode::Off] {
                                ui.selectable_value(&mut self.web_search, mode, mode.label());
                            }
                        }).response.on_hover_text("Auto uses the local model to decide when web evidence is needed. Search sends only the current question to DuckDuckGo, never chat history or project files.");
                    appearance::muted(ui, match self.web_search {
                        Mode::Auto => "Searches online when needed · current question only",
                        Mode::Always => "Searches online for each new question",
                        Mode::Off => "Offline · no new web searches",
                    });
                }
            });
            if self.screen == Screen::Work {
                self.work_workflow_controls(ui);
            }
        });
    }

    fn work_workflow_controls(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label("Workflow for next local run");
            ui.selectable_value(&mut self.work_workflow, None, "None");
            for (preset, label) in [
                (Workflow::FocusedChange, "Focused change"),
                (Workflow::CheckedChange, "Checked change"),
            ] {
                let button = ui.selectable_value(&mut self.work_workflow, Some(preset), label);
                if let Some(description) = preset.description() {
                    button.on_hover_text(description);
                }
            }
        });
        if let Some(description) = self.work_workflow.and_then(Workflow::description) {
            appearance::muted(ui, description);
        }
        appearance::muted(
            ui,
            "Optional guidance only. It changes no checks or permissions. Re-select before resuming.",
        );
    }

    #[cfg(feature = "cuda")]
    fn gpu_control(&mut self, ui: &mut egui::Ui) {
        use crate::resources::{GPU_AUTO, GPU_BALANCED};
        egui::ComboBox::from_id_salt("inference_device")
            .selected_text(match self.gpu_layers {
                GPU_AUTO => "NVIDIA GPU Auto",
                GPU_BALANCED => "NVIDIA GPU Balanced",
                _ => "CPU",
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.gpu_layers, 0, "CPU");
                ui.selectable_value(&mut self.gpu_layers, GPU_AUTO, "NVIDIA GPU Auto");
                ui.selectable_value(&mut self.gpu_layers, GPU_BALANCED, "NVIDIA GPU Balanced");
            });
    }

    fn welcome(&mut self, ui: &mut egui::Ui) {
        let chat = self.screen == Screen::Chat;
        ui.add_space(12.0);
        appearance::surface().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            appearance::logo(ui, 48.0);
            ui.label(RichText::new(if chat { "Start a conversation" } else { "Start a coding task" })
                .size(28.0).strong());
            appearance::muted(ui, if chat {
                "Ask a question or reason through a problem with your local model."
            } else {
                "Choose a project and a local model. Review the diff and check results before applying."
            });
            if self.worker.is_none() {
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    if !chat && self.repo.is_none()
                        && ui.add(appearance::primary("Choose project")).clicked()
                    {
                        self.choose_project();
                    }
                    if self.model.is_none() && ui.button("Choose GGUF model").clicked() {
                        self.choose_model();
                    }
                    if self.model.is_some() && (chat || self.repo.is_some())
                        && ui.add(appearance::primary(if chat { "Write a message" } else { "Describe the task" })).clicked()
                    {
                        ui.memory_mut(|memory| memory.request_focus(composer_id(self.screen)));
                    }
                });
            }
        });
    }

    fn result(&mut self, ui: &mut egui::Ui) {
        match self.screen {
            Screen::Chat if self.messages.is_empty() => self.welcome(ui),
            Screen::Chat => {
                for (index, message) in self.messages.iter().enumerate() {
                    if let Some(activity) = self.chat_activity.get(&index) {
                        activity.show(ui, ("chat_activity", index));
                    }
                    chat_card(ui, &message.role, &message.content);
                    if let Some(sources) = self.web_sources.get(&index) {
                        ui.horizontal_wrapped(|ui| {
                            for (index, source) in sources.iter().enumerate() {
                                ui.hyperlink_to(
                                    format!("[{}] {}", index + 1, source.title),
                                    &source.url,
                                );
                            }
                        });
                    }
                }
                if let Some(activity) = &self.activity {
                    activity.show(ui, "active_chat_activity");
                }
                if !self.chat_preview.is_empty() {
                    chat_card(ui, &Role::Assistant, &self.chat_preview);
                }
            }
            Screen::Work => {
                if let Some(activity) = self.activity.as_ref().or(self.work_activity.as_ref()) {
                    activity.show(ui, "work_activity");
                }
                if let Some(report) = &self.report {
                    if task_result(ui, report, &mut self.diff_rows, self.worker.is_none()) {
                        self.apply();
                    }
                } else if self.worker.is_none() {
                    self.welcome(ui);
                } else {
                    appearance::surface().show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.strong("Task in progress");
                        appearance::muted(ui, "Proposals and check results will appear here.");
                    });
                }
            }
            Screen::Agents => {
                let model = self.model_args();
                self.hub.body(ui, &self.hub_draft, model);
            }
        }
    }

    fn composer(&mut self, ui: &mut egui::Ui) {
        if self.screen == Screen::Agents {
            self.hub.composer(ui, &mut self.hub_draft);
            return;
        }
        let chat = self.screen == Screen::Chat;
        let ready = self.model.is_some() && (chat || self.repo.is_some());
        let idle = self.worker.is_none();
        if !self.status.is_empty() || !idle {
            ui.horizontal_wrapped(|ui| {
                if !idle {
                    if self.appearance.reduce_motion {
                        ui.label(RichText::new("Working").color(ACCENT));
                    } else {
                        ui.spinner();
                    }
                }
                if !self.status.is_empty() {
                    ui.label(RichText::new(&self.status).color(if self.status_error {
                        ERROR
                    } else {
                        MUTED
                    }));
                }
            });
        }
        let editing = if chat {
            &mut self.chat_draft
        } else {
            &mut self.task_draft
        };
        let edit = ui.add_enabled(
            idle,
            egui::TextEdit::multiline(editing)
                .id(composer_id(self.screen))
                .desired_width(f32::INFINITY)
                .desired_rows(3)
                .hint_text(if chat {
                    "Message Lyra…"
                } else {
                    "Describe the coding task…"
                }),
        );
        let can_submit = ready && !editing.trim().is_empty() && idle;
        let shortcut = edit.has_focus()
            && ui.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter));
        ui.horizontal_wrapped(|ui| {
            if let Some(worker) = &self.worker {
                let cancelling = worker.cancel.load(Ordering::Relaxed);
                if ui
                    .add_enabled(
                        !cancelling,
                        egui::Button::new(if cancelling {
                            "Cancelling…"
                        } else {
                            "Cancel"
                        }),
                    )
                    .clicked()
                {
                    worker.cancel.store(true, Ordering::Relaxed);
                }
                return;
            }
            if ui
                .add_enabled(
                    can_submit,
                    appearance::primary(if chat { "Send" } else { "Run task" }),
                )
                .clicked()
                || (can_submit && shortcut)
            {
                self.submit();
                return;
            }
            if !ready {
                appearance::muted(
                    ui,
                    if self.model.is_none() {
                        "Choose a GGUF model to continue."
                    } else {
                        "Choose a project to continue."
                    },
                );
            } else {
                appearance::muted(
                    ui,
                    if cfg!(target_os = "macos") {
                        "⌘+Enter to submit"
                    } else {
                        "Ctrl+Enter to submit"
                    },
                );
            }
            if !chat
                && self.model.is_some()
                && self.report.as_ref().is_some_and(|report| {
                    matches!(report.state, TaskState::Running | TaskState::Cancelled)
                })
                && ui.button("Resume task").clicked()
            {
                self.resume();
            }
        });
    }

    fn splash(&mut self, ui: &mut egui::Ui) -> bool {
        if self.splash_finished {
            return false;
        }
        let elapsed = self
            .splash_started
            .get_or_insert_with(Instant::now)
            .elapsed();
        let still = self.appearance.reduce_motion;
        let duration = if still { STARTUP_STILL } else { STARTUP };
        if elapsed >= duration || ui.input(|input| input.key_pressed(egui::Key::Escape)) {
            self.splash_finished = true;
            return false;
        }
        let progress = elapsed.as_secs_f32() / duration.as_secs_f32();
        let opacity = if still {
            1.0
        } else {
            (1.2 - progress * 1.2).clamp(0.0, 1.0)
        };
        egui::Area::new(egui::Id::unique("lyra_startup"))
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ui.ctx(), |ui| {
                ui.set_opacity(opacity);
                ui.vertical_centered(|ui| {
                    ui.set_width(200.0);
                    appearance::logo(ui, 98.0);
                    ui.add_space(12.0);
                    ui.label(RichText::new("Lyra").size(43.0).strong());
                    ui.label(RichText::new("Opening workspace").color(MUTED));
                });
            });
        let repaint = if still {
            duration.saturating_sub(elapsed)
        } else {
            Duration::from_millis(16)
        };
        ui.ctx().request_repaint_after(repaint);
        true
    }
}

fn run_chat(
    model: &inference::GenerateArgs,
    messages: &[Message],
    question: &str,
    previous_sources: &[super::web_search::Source],
    mode: super::web_search::Mode,
    cancel: &AtomicBool,
    send: &mpsc::Sender<Output>,
) -> io::Result<()> {
    use super::web_search::{self, Mode, Route};
    let _ = send.send(Output::Progress(
        if mode == Mode::Auto {
            "Deciding whether web evidence is needed locally…"
        } else {
            "Loading local model…"
        }
        .into(),
    ));
    inference::with_cancellable_session(model, cancel, |session| {
        let route = web_search::route(mode, question, !previous_sources.is_empty(), || {
            let mut decision = Vec::new();
            session.complete_with_system(
                &serde_json::json!({"question":question}).to_string(),
                Some(web_search::ROUTE_POLICY),
                Some(web_search::ROUTE_GRAMMAR),
                &mut decision,
            )?;
            Ok(decision)
        })?;
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Chat cancelled"));
        }
        match route {
            Route::Reuse => {
                let _ = send.send(Output::Web(web_search::reuse_answer(
                    question,
                    previous_sources,
                )));
            }
            Route::Unavailable => {
                let _ = send.send(Output::Web(web_search::Answer::unavailable(question)));
            }
            Route::Search => {
                let _ = send.send(Output::Progress(
                    "Searching DuckDuckGo (current question only)…".into(),
                ));
                let sources = match web_search::search(question, cancel) {
                    Ok(sources) => sources,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
                    Err(_) => Vec::new(),
                };
                let mut answer = web_search::Answer::unavailable(question);
                if !sources.is_empty() {
                    let _ = send.send(Output::Progress(
                        "Selecting relevant source excerpts…".into(),
                    ));
                    let mut selected = Vec::new();
                    if session
                        .complete_with_system(
                            &web_search::selection_prompt(question, &sources),
                            Some(web_search::SELECTION_POLICY),
                            Some(web_search::SELECTION_GRAMMAR),
                            &mut selected,
                        )
                        .is_ok()
                    {
                        answer = web_search::answer(question, &sources, &selected);
                    }
                }
                if cancel.load(Ordering::Relaxed) {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "Search cancelled",
                    ));
                }
                let _ = send.send(Output::Web(answer));
            }
            Route::Local => {
                let _ = send.send(Output::Progress(
                    "Answering locally (no web search)…".into(),
                ));
                let messages = match fit_history(messages, session.input_token_limit(), |turns| {
                    session.prompt_tokens(&offline_messages(turns))
                }) {
                    Ok(messages) => messages,
                    Err(error) if error.kind() == io::ErrorKind::InvalidInput => {
                        let _ = send.send(Output::Rejected(error.to_string()));
                        return Ok(());
                    }
                    Err(error) => return Err(error),
                };
                let mut response = ChatWriter {
                    sender: send,
                    content: String::new(),
                };
                session.complete_chat_messages(&offline_messages(messages), &mut response)?;
                let _ = send.send(Output::Chat(response.content));
            }
        }
        Ok(())
    })
}

fn offline_messages(messages: &[Message]) -> Vec<Message> {
    let mut result = vec![Message {
        role: Role::System,
        content: "You are Lyra. Answer in the user's language. This is offline chat: no web search, URLs, or project files have been opened. Never claim to have searched or verified. Assistant history is not a verified source. Do not guess descriptions of unfamiliar named projects, people or servers. If evidence is missing, say you do not know and ask for context or suggest enabling Web search. Do not invent facts or sources.".into(),
    }];
    result.extend_from_slice(messages);
    result
}

/// Keep larger windows available, but never exceed the trained context of the model.
fn fit_context(requested: Option<u32>, trained: Option<u32>) -> u32 {
    let requested = requested.unwrap_or(8192);
    trained
        .map_or(requested, |trained| requested.min(trained))
        .clamp(512, 32768)
}

/// Drop the oldest complete turns until the conversation fits the input budget.
/// A conversation that already fits is returned unchanged.
fn fit_history(
    messages: &[Message],
    limit: usize,
    mut tokens: impl FnMut(&[Message]) -> io::Result<usize>,
) -> io::Result<&[Message]> {
    let mut start = 0;
    loop {
        let window = &messages[start..];
        if tokens(window)? <= limit {
            return Ok(window);
        }
        let next = window
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, message)| message.role == Role::User)
            .map(|(index, _)| start + index);
        match next {
            Some(next) => start = next,
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "The message exceeds the model context. Shorten it or choose a larger context.",
                ));
            }
        }
    }
}

fn new_work_report(
    repo: PathBuf,
    task: String,
    checker: Option<&Path>,
    reviewer: bool,
) -> io::Result<TaskReport> {
    TaskReport::new(TaskRequest {
        repo,
        task,
        files: Vec::new(),
        check: checker.map(executor::load_config).transpose()?,
        max_calls: 32,
        reviewer,
    })
}

fn run_task(
    model: &inference::GenerateArgs,
    cancel: &AtomicBool,
    send: &mpsc::Sender<Output>,
    folder: PathBuf,
    store: TaskStore,
    report: &mut TaskReport,
    guidance: Option<&str>,
) -> io::Result<()> {
    let _ = send.send(Output::Progress("Loading local model…".into()));
    let result = inference::with_cancellable_session(model, cancel, |session| {
        report.run_local_with_guidance(session, guidance, &mut |report| {
            store.save(report)?;
            if let Some(event) = report.events.last() {
                let _ = send.send(Output::Progress(format!(
                    "Step {} · {} · {}",
                    event.call, event.action, event.detail
                )));
            }
            Ok(())
        })
    });
    drop(store);
    let report = TaskStore::open(&folder)?.load()?;
    let _ = send.send(Output::Task(folder, Box::new(report)));
    result
}

impl Drop for Desktop {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.cancel.store(true, Ordering::Relaxed);
            let _ = worker.thread.join();
        }
    }
}

fn composer_id(screen: Screen) -> egui::Id {
    egui::Id::unique(("lyra_composer", screen.label()))
}

fn chat_card(ui: &mut egui::Ui, role: &Role, text: &str) {
    ui.add_space(12.0);
    if *role == Role::User {
        egui::Frame::new()
            .fill(ui.visuals().faint_bg_color)
            .corner_radius(12)
            .inner_margin(12)
            .show(ui, |ui| {
                appearance::muted(ui, "You");
                ui.add(egui::Label::new(text).selectable(true));
            });
    } else {
        transcript::markdown(ui, text);
        ui.add_space(4.0);
        if ui.small_button("Copy answer").clicked() {
            ui.ctx().copy_text(text.to_owned());
        }
    }
    ui.add_space(8.0);
}

fn code_blocks(mut text: &str) -> Vec<(Option<&str>, &str)> {
    let mut blocks = Vec::new();
    while !text.is_empty() {
        let fence = if text.starts_with("```") {
            Some(0)
        } else {
            text.find("\n```").map(|index| index + 1)
        };
        let Some(fence) = fence else {
            blocks.push((None, text));
            break;
        };
        if fence > 0 {
            blocks.push((None, text[..fence].trim_end()));
        }
        let Some((language, code)) = text[fence + 3..].split_once('\n') else {
            blocks.push((None, &text[fence..]));
            break;
        };
        let language = language.trim();
        let language = if language.is_empty() {
            "Code"
        } else {
            language
        };
        let end = code
            .split_inclusive('\n')
            .scan(0, |position, line| {
                let start = *position;
                *position += line.len();
                Some((start, *position, line))
            })
            .find(|(_, _, line)| line.trim_end() == "```");
        if let Some((start, after, _)) = end {
            blocks.push((Some(language), code[..start].trim_end_matches(['\r', '\n'])));
            text = code[after..].trim_start_matches(['\r', '\n']);
        } else {
            blocks.push((Some(language), code));
            break;
        }
    }
    blocks
}

fn task_result(
    ui: &mut egui::Ui,
    report: &TaskReport,
    diff_rows: &mut BTreeMap<usize, Vec<(diff::Tag, String)>>,
    idle: bool,
) -> bool {
    let (state, tone) = match report.state {
        TaskState::Running => ("Interrupted or running", WARNING),
        TaskState::ReadyToApply => ("Ready for review", ACCENT),
        TaskState::Complete => ("Complete", SUCCESS),
        TaskState::Failed => ("Task failed", ERROR),
        TaskState::Cancelled => ("Cancelled", WARNING),
        TaskState::Applying => ("Publication needs reconciliation", WARNING),
        TaskState::Applied => ("Applied", SUCCESS),
    };
    let mut apply = false;
    appearance::surface().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.heading("Task result");
            appearance::chip(ui, state, tone);
        });
        if !report.summary.is_empty() {
            ui.label(&report.summary);
        }
        appearance::muted(
            ui,
            format!(
                "{} · {} model calls",
                report.request.repo.display(),
                report.calls
            ),
        );
        ui.separator();
        match &report.verification {
            Verification::Skipped => {
                appearance::chip(ui, "Verification skipped", WARNING);
            }
            Verification::Unavailable { message } => {
                ui.label(RichText::new(message).color(WARNING));
            }
            Verification::Passed { result } | Verification::Failed { result } => {
                let (label, color) = if result.passed() {
                    ("Verification passed", SUCCESS)
                } else {
                    ("Verification failed", ERROR)
                };
                ui.collapsing(RichText::new(label).color(color).strong(), |ui| {
                    if !result.stdout.is_empty() {
                        ui.monospace(&result.stdout);
                    }
                    if !result.stderr.is_empty() {
                        ui.monospace(&result.stderr);
                    }
                    if result.stdout.is_empty() && result.stderr.is_empty() {
                        appearance::muted(ui, "No output from the checker.");
                    }
                });
            }
        }
    });
    if !report.proposals.is_empty() {
        appearance::surface().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.strong(format!("Proposed files ({})", report.proposals.len()));
            for (index, proposal) in report.proposals.iter().enumerate() {
                ui.collapsing(&proposal.path, |ui| {
                    let rows = diff_rows.entry(index).or_insert_with(|| {
                        diff::lines(&proposal.original, &proposal.replacement)
                            .into_iter()
                            .map(|(tag, line)| {
                                (tag, line.trim_end_matches(['\n', '\r']).to_owned())
                            })
                            .collect()
                    });
                    show_diff(ui, rows);
                });
            }
            if matches!(report.state, TaskState::ReadyToApply | TaskState::Applying) {
                ui.add_space(4.0);
                apply = ui
                    .add_enabled(idle, appearance::primary("Apply changes"))
                    .clicked();
            }
        });
    }
    apply
}

fn show_diff(ui: &mut egui::Ui, rows: &[(diff::Tag, String)]) {
    let height = ui.text_style_height(&egui::TextStyle::Monospace);
    egui::ScrollArea::both()
        .max_height(320.0)
        .auto_shrink([false, true])
        .show_rows(ui, height, rows.len(), |ui, range| {
            for (tag, line) in &rows[range] {
                let (prefix, color) = match tag {
                    diff::Tag::Same => (" ", MUTED),
                    diff::Tag::Added => ("+", SUCCESS),
                    diff::Tag::Removed => ("-", ERROR),
                };
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("{prefix} {line}"))
                            .monospace()
                            .color(color),
                    )
                    .wrap_mode(egui::TextWrapMode::Extend),
                );
            }
        });
}

impl eframe::App for Desktop {
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.collect();
        self.hub.poll();
        if self.worker.is_some() || self.hub.busy() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        appearance::background(ui.ctx(), self.transparent_window);
        if self.splash(ui) {
            return;
        }
        if let Some(folder) = self.pending_hub.take() {
            self.hub.open(folder);
        }
        let edge = appearance::surface().outer_margin(egui::Margin::same(8));
        egui::Panel::left("lyra_sidebar")
            .exact_size(178.0)
            .frame(edge)
            .show(ui, |ui| self.sidebar(ui));
        egui::Panel::top("lyra_controls")
            .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(16, 12)))
            .show(ui, |ui| self.controls(ui));
        egui::Panel::bottom("lyra_composer")
            .frame(edge)
            .show(ui, |ui| self.composer(ui));
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(12, 4)))
            .show(ui, |ui| {
                let elapsed = self.screen_entered.elapsed();
                if !self.appearance.reduce_motion && elapsed < TRANSITION {
                    ui.set_opacity(0.72 + 0.28 * elapsed.as_secs_f32() / TRANSITION.as_secs_f32());
                    ui.ctx().request_repaint_after(Duration::from_millis(16));
                }
                egui::ScrollArea::vertical()
                    .id_salt(self.screen.label())
                    .stick_to_bottom(self.screen == Screen::Chat)
                    .show(ui, |ui| self.result(ui));
            });
        self.settings(ui.ctx());
        if let Some(rendered) = &self.smoke {
            match self.smoke_step {
                0 => {
                    self.messages = vec![Message {
                        role: Role::User,
                        content: "UI smoke fixture: show a formatted answer".into(),
                    }, Message {
                        role: Role::Assistant,
                        content: "**Formatted answers** use paragraphs, lists and links. This is a UI fixture; no search or command was executed.\n\n- **Auto** decides whether web evidence is needed.\n- Follow a [source link](https://example.org) to inspect evidence.\n- Copy inline code such as `2 + 3` or the block below.\n\n```rust\nfn main() {\n    println!(\"Hello, Lyra!\");\n}\n```\n\nIf evidence is unavailable, Lyra should say so.".into(),
                    }];
                    let mut activity = transcript::Activity::new();
                    activity.record("Rendered a presentation fixture (no worker was started)");
                    activity.finish();
                    self.chat_activity.insert(1, activity);
                    self.select_screen(Screen::Chat);
                }
                1 if self.screen_entered.elapsed() < Duration::from_secs(3) => {
                    ui.ctx().request_repaint_after(Duration::from_millis(100));
                    return;
                }
                1 => self.select_screen(Screen::Agents),
                _ => {
                    rendered.store(true, Ordering::Relaxed);
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    return;
                }
            }
            self.smoke_step += 1;
            ui.ctx().request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(role: Role, content: &str) -> Message {
        Message {
            role,
            content: content.into(),
        }
    }

    fn render_controls(
        desktop: &mut Desktop,
        context: &egui::Context,
        events: Vec<egui::Event>,
    ) -> Vec<(String, egui::Pos2)> {
        fn collect(shape: egui::Shape, output: &mut Vec<(String, egui::Pos2)>) {
            match shape {
                egui::Shape::Text(text) => output.push((
                    text.galley.text().to_owned(),
                    text.visual_bounding_rect().center(),
                )),
                egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        collect(shape, output);
                    }
                }
                _ => {}
            }
        }
        let mut output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 800.0),
                )),
                events,
                ..Default::default()
            },
            |ui| desktop.controls(ui),
        );
        output.textures_delta.clear(); // No renderer is running in this fixture.
        let mut text = Vec::new();
        for clipped in output.shapes {
            collect(clipped.shape, &mut text);
        }
        text
    }

    fn click_control(desktop: &mut Desktop, context: &egui::Context, label: &str) {
        let pos = render_controls(desktop, context, Vec::new())
            .into_iter()
            .find_map(|(text, pos)| (text == label).then_some(pos))
            .unwrap_or_else(|| panic!("Missing control: {label}"));
        render_controls(desktop, context, vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            render_controls(
                desktop,
                context,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
    }

    #[test]
    fn work_view_selects_guidance_once_without_carrying_it_into_chat_or_saved_tasks() {
        let mut desktop = Desktop::new(None, Appearance::default(), None);
        let context = egui::Context::default();
        assert_eq!(desktop.take_work_guidance().unwrap(), None);
        click_control(&mut desktop, &context, "Focused change");
        assert!(
            render_controls(&mut desktop, &context, Vec::new())
                .iter()
                .any(|(label, _)| Some(label.as_str()) == Workflow::FocusedChange.description())
        );
        assert!(
            desktop
                .take_work_guidance()
                .unwrap()
                .unwrap()
                .contains("Skill: focused-change")
        );
        assert_eq!(desktop.take_work_guidance().unwrap(), None);
        click_control(&mut desktop, &context, "Checked change");
        assert_eq!(desktop.work_workflow, Some(Workflow::CheckedChange));
        desktop.screen = Screen::Chat;
        assert!(
            render_controls(&mut desktop, &context, Vec::new())
                .iter()
                .all(|(label, _)| !label.contains("Workflow for next local run"))
        );
        desktop.screen = Screen::Work;

        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let report = new_work_report(repo, "Existing task".into(), None, false).unwrap();
        let folder = root.path().join("task-state");
        drop(TaskStore::create(&folder, &report).unwrap());
        desktop.open_state(folder);
        assert_eq!(
            desktop.report.as_ref().unwrap().request.task,
            "Existing task"
        );
        assert_eq!(desktop.take_work_guidance().unwrap(), None);
        click_control(&mut desktop, &context, "Checked change");
        assert!(
            desktop
                .take_work_guidance()
                .unwrap()
                .unwrap()
                .contains("Skill: checked-change")
        );
        assert_eq!(desktop.take_work_guidance().unwrap(), None);
    }

    #[test]
    fn selected_work_guide_keeps_the_owner_checker_and_explicit_apply() {
        use crate::executor::{ExecutionRequest, VerificationResult};
        use serde_json::{Value, json};

        let mut desktop = Desktop::new(None, Appearance::default(), None);
        click_control(&mut desktop, &egui::Context::default(), "Checked change");
        let guidance = desktop.take_work_guidance().unwrap();
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let source = repo.join("maths.py");
        let original = "def add(a, b):\n    return a - b\n";
        let expected = "def add(a, b):\n    return a + b\n";
        std::fs::write(&source, original).unwrap();
        let checker_path = root.path().join("check.json");
        let checker = ExecutionRequest {
            image: format!("example@sha256:{}", "0".repeat(64)),
            program: "python".into(),
            args: vec!["-c".into(), "assert True".into()],
            timeout_secs: 15,
            memory_mib: 256,
        };
        std::fs::write(&checker_path, serde_json::to_vec(&checker).unwrap()).unwrap();
        let task = "Repair addition without changing the configured check";
        let mut report = new_work_report(repo, task.into(), Some(&checker_path), false).unwrap();
        let folder = root.path().join("task-state");
        let store = TaskStore::create(&folder, &report).unwrap();
        let mut actions = [
            json!({"tool":"replace","path":"maths.py","old":"a - b","new":"a * b"}),
            json!({"tool":"finish","summary":"Proposed replacement"}),
            json!({"tool":"replace","path":"maths.py","old":"a * b","new":"a + b"}),
            json!({"tool":"finish","summary":"Fixed addition"}),
        ]
        .into_iter();
        let mut checks = 0;
        report
            .run_with_checker(
                &AtomicBool::new(false),
                &mut |prompt| {
                    let mut prompt: Value = serde_json::from_str(prompt)?;
                    assert!(super::super::workflow::add_guidance(
                        &mut prompt,
                        guidance.as_deref()
                    ));
                    assert!(
                        prompt["workflow_guidance"]
                            .as_str()
                            .unwrap()
                            .contains("Skill: checked-change")
                    );
                    assert_eq!(prompt["task"], task);
                    Ok(actions.next().unwrap().to_string())
                },
                &mut |request, edits, _| {
                    checks += 1;
                    assert_eq!(request.check.as_ref().unwrap().image, checker.image);
                    assert_eq!(request.check.as_ref().unwrap().args, checker.args);
                    assert_eq!(std::fs::read_to_string(&source)?, original);
                    Ok(VerificationResult {
                        exit_code: Some(if edits[0].replacement == expected {
                            0
                        } else {
                            1
                        }),
                        timed_out: false,
                        cancelled: false,
                        stdout: String::new(),
                        stderr: String::new(),
                        output_truncated: false,
                        elapsed_ms: 1,
                        cleanup_confirmed: true,
                        source_sha256: Some(executor::candidate_source_hash(&request.repo, edits)?),
                        source_scope: vec!["maths.py".into()],
                    })
                },
                &mut |report| store.save(report),
            )
            .unwrap();

        assert_eq!(checks, 2, "the failed check must require a repair");
        let saved = store.load().unwrap();
        assert_eq!(saved.state, TaskState::ReadyToApply);
        assert_eq!(saved.request.task, task);
        assert!(
            !serde_json::to_string(&saved)
                .unwrap()
                .contains("workflow_guidance")
        );
        assert_eq!(std::fs::read_to_string(&source).unwrap(), original);
        assert_eq!(store.apply().unwrap().state, TaskState::Applied);
        assert_eq!(std::fs::read_to_string(&source).unwrap(), expected);
    }

    #[test]
    fn context_follows_the_trained_window_and_the_user_choice() {
        assert_eq!(fit_context(None, Some(4096)), 4096);
        assert_eq!(fit_context(None, Some(131_072)), 8192);
        assert_eq!(fit_context(Some(16384), Some(131_072)), 16384);
        assert_eq!(fit_context(Some(16384), Some(2048)), 2048);
        assert_eq!(fit_context(None, None), 8192);
    }

    #[test]
    fn assistant_code_preserves_indent_and_supports_streaming_fences() {
        assert_eq!(
            code_blocks("Example\n```rust\n  let x = 1;\n```\n\nExplanation"),
            vec![
                (None, "Example"),
                (Some("rust"), "  let x = 1;"),
                (None, "Explanation")
            ]
        );
        assert_eq!(
            code_blocks("```\n  partial"),
            vec![(Some("Code"), "  partial")]
        );
        assert_eq!(code_blocks("```rust"), vec![(None, "```rust")]);
    }

    #[test]
    fn rejected_continuation_returns_the_whole_unanswered_turn_for_editing() {
        let mut desktop = Desktop::new(None, Appearance::default(), None);
        desktop.messages = vec![
            message(Role::User, "First question"),
            message(Role::Assistant, "First answer"),
        ];
        desktop.append_chat_draft("Earlier unanswered message".into());
        desktop.append_chat_draft("Oversized continuation".into());
        let count = |turns: &[Message]| Ok(turns.iter().map(|message| message.content.len()).sum());
        let error = fit_history(&desktop.messages, 20, count).unwrap_err();
        let (send, receive) = mpsc::channel();
        desktop.events = Some(receive);
        assert!(send.send(Output::Rejected(error.to_string())).is_ok());
        desktop.collect();

        assert_eq!(desktop.messages.len(), 2);
        assert_eq!(desktop.messages[0].content, "First question");
        assert_eq!(desktop.messages[1].content, "First answer");
        assert_eq!(
            desktop.chat_draft,
            "Earlier unanswered message\n\nOversized continuation"
        );
        assert!(desktop.status_error);

        // A shorter revision is not appended to the rejected row again.
        desktop.append_chat_draft("Short revision".into());
        let fitted = fit_history(&desktop.messages, 20, count).unwrap();
        assert_eq!(fitted.len(), 1);
        assert_eq!(fitted[0].content, "Short revision");
    }

    #[test]
    fn history_drops_whole_old_turns_until_it_fits() {
        let messages = vec![
            message(Role::User, "aaaa"),
            message(Role::Assistant, "bbbb"),
            message(Role::User, "cc"),
            message(Role::Assistant, "dd"),
            message(Role::User, "e"),
        ];
        let count = |turns: &[Message]| Ok(turns.iter().map(|m| m.content.len()).sum());
        assert_eq!(fit_history(&messages, 100, count).unwrap().len(), 5);
        let fitted = fit_history(&messages, 6, count).unwrap();
        assert_eq!(fitted.len(), 3);
        assert_eq!(fitted[0].content, "cc");
        assert!(fit_history(&messages, 0, count).is_err());
    }
}
