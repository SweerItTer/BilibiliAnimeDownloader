mod discover;
mod downloads;
mod preferences;
mod widgets;
#[cfg(windows)]
mod windows_caption;

use crate::{
    backend::{self, Bridge, Command, Event, Operation, Outcome},
    prefs::GuiPrefs,
    update::{self, Status, UpdateState},
};
use bili_core::{AuthSnapshot, CoreError, ErrorCode, JobAction, JobId, JobPhase, QueueSnapshot};
use discover::DiscoverView;
use downloads::QueueView;
#[cfg(not(windows))]
use gpui::MouseButton;
use gpui::{
    div, img, prelude::FluentBuilder, px, rgba, AppContext, Context, Entity, FocusHandle,
    Focusable, InteractiveElement, IntoElement, KeyDownEvent, ObjectFit, ParentElement, Render,
    Rgba, StatefulInteractiveElement, Styled, StyledImage, Subscription, Window, WindowAppearance,
};
use gpui_component::{
    dialog::DialogButtonProps,
    input::{InputEvent, InputState},
    Root, StyledExt, Theme, ThemeMode, WindowExt,
};
use preferences::PreferencesView;
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{mpsc::Sender, Arc},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use widgets::{button, caption_button, heading, Palette, CAPTION_HEIGHT};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Downloads,
    Settings,
    About,
    Account,
}

pub struct App {
    bridge: Option<Bridge>,
    prefs: GuiPrefs,
    output: PathBuf,
    state_dir: PathBuf,
    updates: UpdateState,
    restart: Sender<PathBuf>,
    restart_after_shutdown: Option<PathBuf>,
    focus: FocusHandle,
    native_picker_open: bool,
    page: Page,
    navigation: u64,
    request_navigation: u64,
    account_return: Page,
    account_for: Option<JobId>,
    auth: Option<AuthSnapshot>,
    ready: bool,
    initializing: bool,
    pending: bool,
    pending_since: Option<Instant>,
    recovering_discovery: bool,
    cancelling: bool,
    controls: HashSet<JobId>,
    awaiting_snapshot: HashSet<JobId>,
    snapshot: Arc<QueueSnapshot>,
    error: Option<String>,
    notice: Option<&'static str>,
    discover: DiscoverView,
    download_link: Entity<InputState>,
    last_clipboard: Option<String>,
    queued_clipboard: Option<String>,
    _window_activation: Subscription,
    queue: QueueView,
    settings: PreferencesView,
    confirming_close: bool,
    closing: bool,
    stopped: bool,
    system_dark: bool,
}

impl App {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        bridge: Option<Bridge>,
        output: PathBuf,
        state_dir: PathBuf,
        prefs: GuiPrefs,
        updates: UpdateState,
        restart: Sender<PathBuf>,
        startup_error: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        #[cfg(windows)]
        let startup_error = match windows_caption::install(
            window,
            widgets::CAPTION_HEIGHT,
            widgets::CAPTION_BUTTON_WIDTH,
        ) {
            Ok(()) => startup_error,
            Err(error) => {
                eprintln!("Unable to install the Windows title bar: {error}");
                startup_error.or_else(|| Some("Windows 标题栏初始化失败。".into()))
            }
        };
        if std::env::var_os("BILI_GUI_RENDER_DIAGNOSTICS").is_some() {
            if let Some(gpu) = window.gpu_specs() {
                eprintln!(
                    "GPUI renderer: device={:?} driver={:?} software={}",
                    gpu.device_name, gpu.driver_name, gpu.is_software_emulated
                );
            }
        }
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |app, cx| app.request_close(window, cx))
                .is_err()
        });
        let focus = cx.focus_handle();
        focus.focus(window);
        // Keep keyboard focus within the details overlay while it is open.
        cx.on_focus_in(&focus, window, |app, window, _| {
            app.focus_queue_detail(window);
        })
        .detach();
        // A control can disappear on navigation; retain a window-local key dispatch path.
        cx.on_focus_lost(window, |app, window, cx| {
            if app.queue_detail_open() {
                app.focus_queue_detail(window);
            } else if !window.has_active_dialog(cx) {
                app.focus.focus(window);
            }
        })
        .detach();
        cx.observe_window_appearance(window, |app, window, cx| {
            app.system_dark = system_dark(window);
            cx.notify();
        })
        .detach();
        let download_link =
            cx.new(|cx| InputState::new(window, cx).placeholder("粘贴链接或输入编号"));
        cx.subscribe_in(
            &download_link,
            window,
            |app, input, event, _, cx| match event {
                InputEvent::PressEnter { secondary: false } => {
                    app.resolve_download(&input.read(cx).value(), false, cx);
                }
                InputEvent::Change => cx.notify(),
                _ => {}
            },
        )
        .detach();
        // New download is rendered in the separate dialog layer.
        let entity = cx.entity();
        cx.observe_in(&entity, window, |app, _, window, _| {
            if app.new_download_open() {
                window.refresh();
            }
        })
        .detach();
        let window_activation = cx.observe_window_activation(window, |app, window, cx| {
            if !window.is_window_active() || !app.prefs.check_clipboard {
                return;
            }
            let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
                return;
            };
            let text = text.trim();
            if text.is_empty() || app.last_clipboard.as_deref() == Some(text) {
                return;
            }
            app.last_clipboard = Some(text.to_owned());
            if window.has_active_dialog(cx) || app.queue_detail_open() {
                return;
            }
            app.resolve_download(text, true, cx);
        });
        let wake = bridge.as_ref().map(|bridge| Arc::clone(&bridge.changed));
        cx.spawn_in(window, async move |weak, cx| loop {
            let interval = match weak.update_in(cx, |app, window, cx| app.collect(window, cx)) {
                Ok(interval) => interval,
                Err(_) => break,
            };
            let deadline = cx.background_executor().timer(interval);
            if let Some(wake) = &wake {
                tokio::select! { _ = wake.notified() => {}, _ = deadline => {} }
            } else {
                deadline.await;
            }
        })
        .detach();
        let settings = PreferencesView::new(window, cx, prefs.opacity);
        Self {
            initializing: bridge.is_some(),
            bridge,
            output,
            state_dir,
            updates,
            restart,
            restart_after_shutdown: None,
            focus,
            native_picker_open: false,
            page: Page::Downloads,
            navigation: 0,
            request_navigation: 0,
            prefs,
            account_return: Page::Downloads,
            account_for: None,
            auth: None,
            ready: false,
            pending: false,
            pending_since: None,
            recovering_discovery: false,
            cancelling: false,
            controls: HashSet::new(),
            awaiting_snapshot: HashSet::new(),
            snapshot: Arc::new(QueueSnapshot::default()),
            error: startup_error,
            notice: None,
            discover: DiscoverView::new(window, cx),
            download_link,
            last_clipboard: None,
            queued_clipboard: None,
            _window_activation: window_activation,
            queue: QueueView::default(),
            settings,
            confirming_close: false,
            closing: false,
            stopped: false,
            system_dark: system_dark(window),
        }
    }

    fn palette(&self) -> Palette {
        widgets::palette(
            &self.prefs,
            self.prefs.resolved_dark(Some(self.system_dark)),
        )
    }

    fn send(&mut self, command: Command) -> bool {
        match self
            .bridge
            .as_ref()
            .map_or(Err("下载后台不可用。"), |bridge| {
                bridge.send(command)
            }) {
            Ok(()) => true,
            Err(error) => {
                self.error = Some(error.to_owned());
                false
            }
        }
    }

    fn request(&mut self, operation: Operation, cx: &mut Context<Self>) {
        let needs_current_queue = matches!(
            &operation,
            Operation::Prepare { .. } | Operation::Remove { .. }
        );
        if self.ready
            && !self.pending
            && !self.closing
            && (!needs_current_queue || self.awaiting_snapshot.is_empty())
        {
            let discovery = matches!(&operation, Operation::Resolve(_));
            let inline_feedback = matches!(&operation, Operation::OutputInfo(_));
            if self.send(Command::Run(operation)) {
                self.pending = true;
                self.pending_since = Some(Instant::now());
                self.request_navigation = self.navigation;
                self.recovering_discovery = discovery;
                if !inline_feedback {
                    self.error = None;
                    self.notice = None;
                }
            }
        }
        cx.notify();
    }

    fn control(&mut self, id: JobId, action: JobAction, cx: &mut Context<Self>) {
        if self.ready
            && !self.closing
            && !self.controls.contains(&id)
            && self.send(Command::Control(id, action))
        {
            self.controls.insert(id);
        }
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.pending && !self.cancelling && self.send(Command::Cancel) {
            self.cancelling = true;
            self.discover_cancelled();
        }
        cx.notify();
    }

    fn persist(&mut self, cx: &mut Context<Self>) {
        self.prefs.save();
        cx.notify();
    }

    fn navigate(&mut self, page: Page, cx: &mut Context<Self>) {
        if self.page != page {
            self.page = page;
            self.navigation = self.navigation.wrapping_add(1);
        }
        cx.notify();
    }

    fn navigation_shortcuts_blocked(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.closing
            || self.confirming_close
            || self.native_picker_open
            || !window.is_window_active()
            || window.has_active_dialog(cx)
            || self.queue_detail_open()
            || window
                .focused_input(cx)
                .is_some_and(|input| input.read(cx).focus_handle(cx).is_focused(window))
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        let key = stroke.key.as_str();
        if key != "u"
            || stroke.modifiers.number_of_modifiers() != 0
            || event.is_held
            || !stroke
                .key_char
                .as_deref()
                .is_some_and(|text| text.eq_ignore_ascii_case(key))
            || self.navigation_shortcuts_blocked(window, cx)
        {
            return;
        }
        if self.page == Page::Account {
            return;
        }
        self.open_account(None, cx);
        cx.stop_propagation();
    }

    fn open_downloads(&mut self, cx: &mut Context<Self>) {
        self.navigate(Page::Downloads, cx);
    }

    fn open_account_for(&mut self, id: JobId, cx: &mut Context<Self>) {
        self.open_account(Some(id), cx);
    }

    fn open_account(&mut self, id: Option<JobId>, cx: &mut Context<Self>) {
        if self.page != Page::Account {
            self.account_return = self.page;
        }
        self.account_for = id;
        self.navigate(Page::Account, cx);
        if !self.pending {
            self.request(Operation::Profiles, cx);
        }
        cx.notify();
    }

    fn return_from_accounts(&mut self, cx: &mut Context<Self>) {
        self.account_for = None;
        self.navigate(self.account_return, cx);
    }

    fn collect_snapshot(&mut self) -> bool {
        let Some(bridge) = &self.bridge else {
            return false;
        };
        let snapshot = bridge.snapshots.borrow();
        if Arc::ptr_eq(&self.snapshot, &snapshot) {
            return false;
        }
        self.snapshot = Arc::clone(&snapshot);
        if !self.awaiting_snapshot.is_empty() {
            for job in &self.snapshot.jobs {
                self.awaiting_snapshot.remove(&job.id);
            }
        }
        true
    }

    fn collect(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Duration {
        let snapshot_changed = self.collect_snapshot();
        let mut changed = snapshot_changed;
        loop {
            let event = self.bridge.as_mut().map(|bridge| bridge.events.try_recv());
            match event {
                Some(Ok(event)) => {
                    self.accept(event, window, cx);
                    changed = true;
                }
                Some(Err(tokio::sync::mpsc::error::TryRecvError::Disconnected))
                    if !self.stopped =>
                {
                    self.stopped = true;
                    self.ready = false;
                    self.initializing = false;
                    self.pending = false;
                    self.closing = false;
                    self.restart_after_shutdown = None;
                    self.pending_since = None;
                    self.preferences_operation_failed(cx);
                    self.fail_queue_media(&CoreError::new(
                        ErrorCode::Shutdown,
                        "downloads bridge stopped",
                    ));
                    self.error = Some("下载后台已停止，请重新启动应用。".into());
                    changed = true;
                    break;
                }
                _ => break,
            }
        }
        // Admission receipts and the latest queue state arrive on separate channels.
        let latest_snapshot_changed = self.collect_snapshot();
        changed |= latest_snapshot_changed;
        if snapshot_changed || latest_snapshot_changed {
            self.sync_queue_detail(window, cx);
        }
        self.finish_new_download(window, cx);
        if !self.prefs.check_clipboard {
            self.queued_clipboard = None;
        } else if self.discover_available()
            && self.page == Page::Downloads
            && !window.has_active_dialog(cx)
            && !self.queue_detail_open()
        {
            if let Some(text) = self.queued_clipboard.take() {
                self.resolve_download(&text, true, cx);
            }
        }
        if !self.closing && self.prefs.update.check_updates && self.updates.automatic_due() {
            self.updates.automatic(self.prefs.update_channel());
            changed = true;
        }
        if self.updates.poll() {
            match self.updates.status() {
                Status::Available(_) | Status::UpToDate | Status::NoCompatibleRelease => {
                    self.prefs.last_check = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();
                    self.prefs.save();
                    if matches!(self.updates.status(), Status::Available(_)) {
                        if self.prefs.update.auto_update
                            && !self.closing
                            && update::restart_entry().is_ok()
                        {
                            self.updates.install();
                        } else if self.updates.should_notify() {
                            self.notice = Some("有可用更新，请前往设置查看。");
                        }
                    }
                }
                Status::Ready { .. } => self.notice = Some("更新已安装，重启后生效。"),
                Status::Error(error) => self.error = Some(error.clone()),
                _ => {}
            }
            changed = true;
        }
        if changed || self.pending_since.is_some() {
            cx.notify();
        }
        if self.updates.status().is_checking() {
            Duration::from_millis(100)
        } else {
            Duration::from_secs(1)
        }
    }

    fn accept(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::Ready => {
                self.ready = true;
                self.initializing = false;
                self.error = None;
                self.request(
                    if self.prefs.remember_login {
                        Operation::RestoreSession
                    } else {
                        Operation::Profiles
                    },
                    cx,
                );
            }
            Event::InitFailed(error) => {
                self.ready = false;
                self.initializing = false;
                self.error = Some(backend::error_message(&error));
            }
            Event::Login(snapshot) => {
                if !self.closing && !self.cancelling {
                    self.preferences_login(snapshot, window, cx);
                }
            }
            Event::Controlled(id, result) => {
                self.controls.remove(&id);
                if let Err(error) = result {
                    self.error = Some(backend::error_message(&error));
                }
            }
            Event::AvatarLoaded(result) => self.queue.avatar_loaded(result),
            Event::Finished(result) => {
                self.pending = false;
                self.pending_since = None;
                let cancelled = std::mem::take(&mut self.cancelling);
                let discovery = std::mem::take(&mut self.recovering_discovery);
                if cancelled && discovery {
                    return;
                }
                match result {
                    Ok(outcome) => {
                        if self.request_navigation != self.navigation
                            && matches!(&outcome, Outcome::Detail(_) | Outcome::Prepared { .. })
                        {
                            self.discard_late_details();
                        } else {
                            self.accept_outcome(outcome, window, cx);
                        }
                    }
                    Err(error) => {
                        if self.fail_queue_media(&error) {
                            return;
                        }
                        let shown_in_discover = self.discover_failed(&error);
                        self.preferences_operation_failed(cx);
                        if !shown_in_discover && error.code != ErrorCode::Cancelled {
                            let mut message = backend::error_message(&error);
                            if let Some(hint) = backend::error_hint(&error) {
                                message.push_str(" · ");
                                message.push_str(&hint);
                            }
                            self.error = Some(message);
                        }
                    }
                }
            }
            Event::Stopped(result) => {
                self.stopped = true;
                self.ready = false;
                self.pending = false;
                self.pending_since = None;
                self.preferences_operation_failed(cx);
                self.controls.clear();
                match &result {
                    Err(error) => self.fail_queue_media(error),
                    Ok(_) => self.fail_queue_media(&CoreError::new(
                        ErrorCode::Shutdown,
                        "downloads bridge stopped",
                    )),
                };
                match result {
                    Ok(_) if self.closing => self.finish_close(cx),
                    Ok(_) => self.error = Some("下载后台已停止。".into()),
                    Err(error) => {
                        self.closing = false;
                        self.restart_after_shutdown = None;
                        self.error = Some(backend::error_message(&error));
                    }
                }
            }
        }
    }

    fn accept_outcome(&mut self, outcome: Outcome, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(&outcome, Outcome::Retargeted(_)) && self.page == Page::Account {
            self.return_from_accounts(cx);
        }
        // A clipboard lookup started before the sheet opened can still finish.
        // Do not stack its dialog on the sheet: Root shares modal return focus.
        if matches!(&outcome, Outcome::Detail(_)) {
            self.close_queue_detail(window, cx);
        }
        if let Some(outcome) = self
            .discover_outcome(outcome, window, cx)
            .and_then(|outcome| self.queue_outcome(outcome, window, cx))
        {
            self.preferences_outcome(outcome, window, cx);
        }
    }

    fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing || self.confirming_close {
            return;
        }
        if !self.prefs.confirm_close
            || self.stopped
            || !self.bridge.as_ref().is_some_and(|bridge| {
                bridge
                    .snapshots
                    .borrow()
                    .jobs
                    .iter()
                    .any(|job| job.phase.is_active() && job.phase != JobPhase::Committing)
            })
        {
            self.begin_close(cx);
            return;
        }
        self.close_queue_detail(window, cx);
        self.confirming_close = true;
        let app = cx.weak_entity();
        let cleanup = app.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let app = app.clone();
            let cleanup = cleanup.clone();
            dialog
                .confirm()
                .title("退出 BiliDL？")
                .child("排队或进行中的下载会暂停，并保留可继续的状态。")
                .button_props(
                    DialogButtonProps::default()
                        .ok_text("保存并退出")
                        .cancel_text("返回"),
                )
                .on_ok(move |_, _, cx| app.update(cx, |app, cx| app.begin_close(cx)).is_ok())
                .on_close(move |_, _, cx| {
                    let _ = cleanup.update(cx, |app, cx| {
                        app.confirming_close = false;
                        cx.notify();
                    });
                })
        });
        cx.notify();
    }

    fn begin_close(&mut self, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.confirming_close = false;
        self.closing = true;
        self.prefs.save();
        if let Some(bridge) = self.bridge.as_ref().filter(|_| !self.stopped) {
            bridge.shutdown();
        } else {
            self.finish_close(cx);
        }
        cx.notify();
    }

    fn finish_close(&mut self, cx: &mut Context<Self>) {
        if let Some(entry) = self.restart_after_shutdown.take() {
            if self.restart.send(entry).is_err() {
                self.closing = false;
                self.error = Some("无法请求重启，请手动打开应用。".into());
                cx.notify();
                return;
            }
        }
        cx.quit();
    }

    fn restart_for_update(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.updates.status(), Status::Ready { .. }) {
            return;
        }
        match update::restart_entry() {
            Ok(entry) => {
                self.restart_after_shutdown = Some(entry);
                self.begin_close(cx);
            }
            Err(error) => {
                self.error = Some(error);
                cx.notify();
            }
        }
    }
}

fn system_dark(window: &Window) -> bool {
    matches!(
        window.appearance(),
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

impl Render for App {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = self.prefs.resolved_dark(Some(self.system_dark));
        let p = self.palette();
        if Theme::global(cx).is_dark() != dark {
            Theme::change(
                if dark {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                },
                Some(window),
                cx,
            );
        }
        let accent: gpui::Hsla = p.accent.into();
        if Theme::global(cx).primary != accent {
            let theme = Theme::global_mut(cx);
            theme.primary = accent;
            theme.primary_hover = accent;
            theme.primary_active = accent;
            theme.primary_foreground = p.on_accent.into();
            theme.ring = accent;
            theme.selection = p.tint.into();
            theme.popover = p.surface.into();
            theme.popover_foreground = p.text.into();
            theme.danger = p.danger.into();
            theme.danger_hover = theme.danger;
            theme.danger_active = theme.danger;
            theme.danger_foreground = gpui::rgb(if dark { 0x30161e } else { 0xffffff }).into();
        }
        let scale = self.prefs.ui_scale;
        window.set_rem_size(px(16. * scale));
        let narrow = f32::from(window.viewport_size().width) < 1024. || self.prefs.compact;
        let background = self
            .settings
            .background(&self.prefs, cx)
            .filter(|_| self.prefs.opacity > 0.);
        let has_background = background.is_some();
        let title_label = div()
            .flex_1()
            .h_full()
            .flex()
            .items_center()
            .px_4()
            .text_xs()
            .font_semibold()
            .text_color(p.text)
            .child("BiliDL");
        #[cfg(not(windows))]
        let title_label = title_label.on_mouse_down(MouseButton::Left, |e, window, _| {
            if e.click_count == 2 {
                window.zoom_window();
            } else {
                window.start_window_move();
            }
        });
        let maximize_icon = if window.is_maximized() {
            "icons/window-restore.svg"
        } else {
            "icons/window-maximize.svg"
        };
        let title = div()
            .h(px(CAPTION_HEIGHT))
            .flex_shrink_0()
            .flex()
            .items_center()
            .bg(p.rail)
            .border_b_1()
            .border_color(Rgba { a: 0.20, ..p.muted })
            .child(title_label)
            .child(caption_button(
                "minimize",
                "icons/window-minimize.svg",
                p,
                #[cfg(not(windows))]
                cx.listener(|_, _, window, _| window.minimize_window()),
            ))
            .child(caption_button(
                "maximize",
                maximize_icon,
                p,
                #[cfg(not(windows))]
                cx.listener(|_, _, window, _| window.zoom_window()),
            ))
            .child(caption_button(
                "close",
                "icons/window-close.svg",
                p,
                #[cfg(not(windows))]
                cx.listener(|app, _, window, cx| app.request_close(window, cx)),
            ));
        let page = match self.page {
            Page::Downloads => self.render_downloads(window, cx).into_any_element(),
            Page::Settings => self.render_preferences(window, cx),
            Page::About => self.render_about(window, cx),
            Page::Account => self.render_accounts(window, cx),
        };
        let banner =
            self.error.as_ref().map(|error| {
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .p_3()
                    .rounded(px(8.))
                    .bg(p.surface)
                    .text_color(p.danger)
                    .child(error.clone())
                    .when(
                        !self.ready && !self.initializing && !self.stopped && self.bridge.is_some(),
                        |d| {
                            d.child(button("retry-init", "重试初始化", p, false).on_click(
                                cx.listener(|app, _, _, cx| {
                                    if app.send(Command::RetryInit) {
                                        app.initializing = true;
                                        app.error = None;
                                    }
                                    cx.notify();
                                }),
                            ))
                        },
                    )
            });
        let content = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .when(self.page != Page::Downloads, |d| {
                d.gap_3().p(if narrow { px(16.) } else { px(24.) }).when(
                    self.page == Page::Settings,
                    |d| {
                        d.child(
                            div().flex().child(
                                button("back-to-downloads", "", p, false)
                                    .gap_2()
                                    .child(crate::icons::glyph("icons/arrow-left.svg", p.text))
                                    .child("返回下载")
                                    .on_click(cx.listener(|app, _, _, cx| app.open_downloads(cx))),
                            ),
                        )
                    },
                )
            })
            .when(has_background, |d| {
                d.bg(Rgba {
                    a: 0.86,
                    ..p.canvas
                })
            })
            .children(banner)
            .when(self.initializing, |d| {
                d.child(div().text_color(p.muted).child("正在初始化下载后台…"))
            })
            .children(
                self.notice
                    .map(|notice| div().text_sm().text_color(p.muted).child(notice)),
            )
            .child(page);
        let detail = self.render_queue_detail(background.as_ref(), p, window, cx);
        let behind = background.map(|image| {
            div().absolute().inset_0().overflow_hidden().child(
                img(image)
                    .object_fit(ObjectFit::Cover)
                    .size_full()
                    .opacity(self.prefs.opacity / 100.),
            )
        });
        let body = div()
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .children(behind)
            .child(content);
        let overlay = if self.closing {
            Some(
                div()
                    .absolute()
                    .inset_0()
                    .occlude()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgba(0x1717178f))
                    .child(
                        div()
                            .w(px(320.))
                            .child(heading("正在保存下载状态…", p))
                            .p_6()
                            .bg(p.canvas)
                            .rounded(px(16.)),
                    ),
            )
        } else {
            None
        };
        div()
            .relative()
            .size_full()
            .bg(p.canvas)
            .text_color(p.text)
            .text_sm()
            .child(
                div()
                    .track_focus(&self.focus)
                    .on_key_down(cx.listener(Self::on_key_down))
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(title)
                    .child(body),
            )
            .children(detail)
            .children(overlay)
    }
}

pub struct Layers(pub gpui::Entity<App>);

impl Render for Layers {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .size_full()
            .child(self.0.clone())
            .children(Root::render_dialog_layer(window, cx))
            .children(Root::render_notification_layer(window, cx))
    }
}
