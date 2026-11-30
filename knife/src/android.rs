//! GameActivity entry point and Android window/input lifecycle.

use std::{
    ffi::CString,
    io,
    path::Path,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use jni::{JavaVM, jni_sig, jni_str, objects::{JObject, JValue}, refs::Global};
use knife_core::exe::Build;
use knife_render::{CANVAS_H, CANVAS_W};
use tracing_subscriber::fmt::MakeWriter;
use winit::{
    event::{Touch, TouchPhase},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    platform::android::{EventLoopBuilderExtAndroid, activity::{AndroidApp, MainEvent, PollEvent}},
};

use crate::{
    App, AppEvent, Cli, ASSETS_DIR_NAME, MOD_ASSETS_DIR_NAME, assets, configure_engine, gamepad,
    ini, save,
};

const SYSTEM_FONT: &str = "nintendo_udsg-r_std_003.bfttf";
/// How long to wait before asking again for a surface that would not come back.
const SURFACE_RETRY: Duration = Duration::from_millis(500);

pub(super) struct State {
    app: AndroidApp,
    surface_ready: bool,
    surface_retry: Option<Instant>,
    focused: bool,
    activity_paused: bool,
    running: bool,
    failed: bool,
    finger: Option<u64>,
}

impl State {
    fn new(app: AndroidApp) -> Self {
        Self {
            app,
            surface_ready: false,
            surface_retry: None,
            focused: false,
            activity_paused: false,
            running: false,
            failed: false,
            finger: None,
        }
    }

    pub(super) fn running(&self) -> bool {
        self.running
    }
}

// The GameActivity entry follows the winit integration in TsukiPort (MPL-2.0),
// Iruma-chi/knife-android- at a4303b6832bfafbc139fe1c77b9d33697643a609,
// engine/knife/src/lib.rs. android-activity owns CPAL's ndk-context lifetime.
#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    let _ = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_level(false)
        .with_env_filter("info,wgpu=warn,naga=warn,android_activity=warn,winit=error")
        .with_writer(Logcat)
        .try_init();

    let event_loop = (|| {
        let files = app.internal_data_path().context("Android did not provide the app files directory")?;
        let cli = game_options(&files)?;
        let mut builder = EventLoop::<AppEvent>::with_user_event();
        let event_loop = builder.with_android_app(app.clone()).build()?;
        Ok::<_, anyhow::Error>((cli, event_loop))
    })();
    let (cli, event_loop) = match event_loop {
        Ok(ready) => ready,
        Err(error) => {
            if show_error(&app, &error) {
                // Keep processing GameActivity commands until Close destroys the Activity.
                let mut destroyed = false;
                while !destroyed {
                    app.poll_events(None, |event| {
                        destroyed = matches!(event, PollEvent::Main(MainEvent::Destroy));
                    });
                }
            }
            return;
        }
    };

    event_loop.set_control_flow(ControlFlow::Wait);
    let _proxy = gamepad::android::attach_proxy(event_loop.create_proxy());
    let mut handler = App::new(cli, State::new(app));
    if let Err(error) = event_loop.run_app(&mut handler) {
        tracing::error!("Android event loop: {error:#}");
    }
}

fn game_options(files: &Path) -> Result<Cli> {
    let ini_path = files.join(ini::FILE_NAME);
    let mut args = vec!["knife".into()];
    match std::fs::read_to_string(&ini_path) {
        Ok(text) => args.extend(ini::to_args(&text, files, &[]).with_context(|| format!("Invalid {}", ini_path.display()))?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).with_context(|| format!("Reading {}", ini_path.display())),
    }
    let mut cli = Cli::try_parse_from(args)?;
    cli.assets_dir.get_or_insert_with(|| files.join(ASSETS_DIR_NAME));
    let mods = files.join(MOD_ASSETS_DIR_NAME);
    if cli.mod_assets_dir.is_none() && mods.is_dir() {
        cli.mod_assets_dir = Some(mods);
    }
    let roots = assets::Roots { base: cli.assets_dir(), mods: cli.mod_assets_dir() };
    let build = assets::detect_build(&roots.base);
    let (art, ui, audio) = match build {
        Build::Japanese => ("allpac", "allui", "knife1.bfsar"),
        Build::Overseas => ("w_allpac", "w_allui", "knife1.bfsar"),
        Build::Witch => ("jallpac", "allui", "witch.bfsar"),
    };
    let mut required = vec!["allscr.mrg".to_owned(), "script_text.mrg".to_owned(), audio.to_owned(), SYSTEM_FONT.to_owned()];
    for name in [art, ui] {
        required.extend(["hed", "nam", "mrg"].map(|ext| format!("{name}.{ext}")));
    }
    let missing: Vec<_> = required.into_iter().filter(|file| !roots.path(file).is_file()).collect();
    ensure!(missing.is_empty(), "Copy the extracted Switch RomFS and shared system font into {}. Missing files: {}.", roots.base.display(), missing.join(", "));

    let save_file = cli.save_file.get_or_insert_with(|| save::default_file_in(files.join("saves"), build));
    if let Some(parent) = save_file.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("Creating save directory {}", parent.display()))?;
    }
    configure_engine(&cli)?;
    tracing::info!(?build, assets = %roots.base.display(), save = %save::file().display(), "Android game data ready");
    Ok(cli)
}

fn show_error(app: &AndroidApp, error: &anyhow::Error) -> bool {
    tracing::error!("Android startup or surface error: {error:#}");
    let call = || -> jni::errors::Result<()> {
        // SAFETY: The AndroidApp keeps both the VM and the borrowed global Activity reference alive.
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
        vm.attach_current_thread_for_scope(|env| {
            let raw = app.activity_as_ptr().cast();
            let activity = unsafe { env.as_cast_raw::<Global<JObject>>(&raw)? };
            let text = env.new_string(format!("{error:#}"))?;
            env.call_method(activity, jni_str!("showStartupError"), jni_sig!("(Ljava/lang/String;)V"), &[JValue::Object(&text)])?;
            Ok(())
        })
    };
    match call() {
        Ok(()) => true,
        Err(error) => {
            tracing::error!("Could not show Android error dialog: {error}");
            false
        }
    }
}

impl App {
    pub(super) fn android_resumed(&mut self, el: &ActiveEventLoop) {
        if self.android.failed {
            return;
        }
        if self.window.is_none() {
            if let Err(error) = self.init(el) {
                self.android_fail(el, error);
                return;
            }
            // silent until the window has the focus
            if let Some(g) = &mut self.game {
                g.sound.set_lifecycle_paused(true);
            }
        } else if let Err(error) = self.android_restore_surface() {
            self.android_surface_lost(error);
            return;
        }
        self.android_surface_ready();
    }

    fn android_surface_ready(&mut self) {
        self.android.surface_retry = None;
        self.android.surface_ready = true;
        self.android_sync_running();
        tracing::info!("Android window ready");
    }

    pub(super) fn android_suspended(&mut self) {
        self.android.surface_retry = None;
        self.android.surface_ready = false;
        if let Some(renderer) = &mut self.renderer {
            renderer.suspend_surface();
        }
        self.android_sync_running();
        tracing::info!("Android window released");
    }

    pub(super) fn android_restore_surface(&mut self) -> Result<()> {
        if let (Some(renderer), Some(window)) = (&mut self.renderer, &self.window)
            && !renderer.has_surface()
        {
            let size = window.inner_size();
            renderer.resume_surface(window.clone(), size.width, size.height)?;
        }
        Ok(())
    }

    /// A lost surface can fail to come back, e.g. while its window is being torn down: stop the game and ask
    /// again until it does or the window goes away (`suspended`).
    pub(super) fn android_surface_lost(&mut self, error: anyhow::Error) {
        if self.android.surface_retry.is_none() {
            tracing::warn!("Android surface unavailable, retrying: {error:#}");
        }
        self.android.surface_retry = Some(Instant::now() + SURFACE_RETRY);
        self.android.surface_ready = false;
        self.android_sync_running();
    }

    pub(super) fn android_about_to_wait(&mut self, el: &ActiveEventLoop) {
        if self.android.surface_retry.is_some_and(|at| Instant::now() >= at) {
            match self.android_restore_surface() {
                Ok(()) => self.android_surface_ready(),
                Err(error) => self.android_surface_lost(error),
            }
        }
        el.set_control_flow(self.android.surface_retry.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }

    pub(super) fn android_fail(&mut self, el: &ActiveEventLoop, error: anyhow::Error) {
        self.android.failed = true;
        self.android_suspended();
        if !show_error(&self.android.app, &error) {
            el.exit();
        }
    }

    pub(super) fn android_focus(&mut self, focused: bool) {
        self.android.focused = focused;
        self.android_sync_running();
    }

    fn android_sync_running(&mut self) {
        let running = self.android.surface_ready && self.android.focused && !self.android.activity_paused;
        if self.android.running == running {
            return;
        }
        self.android.running = running;
        if let Some(game) = &mut self.game {
            game.sound.set_lifecycle_paused(!running);
        }
        if running {
            self.last = Instant::now();
            if let Some(window) = &self.window {
                window.request_redraw();
            }
        } else {
            self.android_reset_input();
            if let (Some(g), Some(ui)) = (&self.game, &mut self.ui) {
                ui.store_global(g);
            }
        }
        tracing::info!(running, "Android game clock");
    }

    fn android_reset_input(&mut self) {
        self.android.finger = None;
        self.wasd.fill(false);
        self.kl.fill(false);
        self.ctrl = false;
        let _ = self.gamepads.android_reset();
        if let (Some(g), Some(ui)) = (&mut self.game, &mut self.ui) {
            ui.android_reset_input();
            g.set_held(false, false);
            g.set_skip(false);
        }
    }

    pub(super) fn android_event(&mut self, el: &ActiveEventLoop, event: AppEvent) {
        match event {
            AppEvent::ActivityPaused(paused) => {
                self.android.activity_paused = paused;
                self.android_sync_running();
            }
            AppEvent::ActivityDestroyed => {
                self.android_suspended();
                el.exit();
            }
            AppEvent::Reset => self.android_reset_input(),
            _ if !self.android.running => {}
            AppEvent::Back => {
                if let (Some(g), Some(ui), Some(r)) = (&mut self.game, &mut self.ui, &self.renderer) {
                    ui.android_back(g, r);
                }
            }
            event => self.gamepads.android_event(event),
        }
    }

    pub(super) fn android_touch(&mut self, touch: Touch) {
        let (x, y) = self.to_canvas(touch.location.x, touch.location.y);
        let (Some(game), Some(ui), Some(renderer)) = (&mut self.game, &mut self.ui, &self.renderer) else { return };
        match touch.phase {
            TouchPhase::Started if self.android.finger.is_none()
                && (0.0..CANVAS_W as f32).contains(&x) && (0.0..CANVAS_H as f32).contains(&y) => {
                self.android.finger = Some(touch.id);
                ui.mouse_move(game, x, y);
                ui.mouse_down(game, renderer);
            }
            TouchPhase::Moved if self.android.finger == Some(touch.id) => ui.mouse_move(game, x, y),
            TouchPhase::Ended if self.android.finger == Some(touch.id) => {
                self.android.finger = None;
                ui.mouse_move(game, x, y);
                ui.mouse_up(game, renderer);
            }
            TouchPhase::Cancelled if self.android.finger == Some(touch.id) => {
                self.android.finger = None;
                ui.mouse_cancel();
            }
            _ => {}
        }
    }
}

struct Logcat;

struct LogEntry {
    priority: ndk_sys::android_LogPriority,
    bytes: Vec<u8>,
}

impl<'a> MakeWriter<'a> for Logcat {
    type Writer = LogEntry;

    fn make_writer(&'a self) -> Self::Writer {
        LogEntry { priority: ndk_sys::android_LogPriority::ANDROID_LOG_INFO, bytes: Vec::new() }
    }

    fn make_writer_for(&'a self, metadata: &tracing::Metadata<'_>) -> Self::Writer {
        use ndk_sys::android_LogPriority as Priority;
        let priority = match *metadata.level() {
            tracing::Level::ERROR => Priority::ANDROID_LOG_ERROR,
            tracing::Level::WARN => Priority::ANDROID_LOG_WARN,
            tracing::Level::INFO => Priority::ANDROID_LOG_INFO,
            tracing::Level::DEBUG => Priority::ANDROID_LOG_DEBUG,
            tracing::Level::TRACE => Priority::ANDROID_LOG_VERBOSE,
        };
        LogEntry { priority, bytes: Vec::new() }
    }
}

impl io::Write for LogEntry {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for LogEntry {
    fn drop(&mut self) {
        if self.bytes.last() == Some(&b'\n') {
            self.bytes.pop();
        }
        if let Ok(text) = CString::new(std::mem::take(&mut self.bytes)) {
            // SAFETY: Both C strings remain valid until liblog has copied the message.
            unsafe { ndk_sys::__android_log_write(self.priority.0 as i32, c"Knife".as_ptr(), text.as_ptr()) };
        }
    }
}
