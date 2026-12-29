//! Link resolution and native download configuration.
use super::{
    widgets::{action_button, Palette},
    App, Page,
};
use crate::{
    backend::{self, AdmissionRequest, Operation, Outcome, PrepareInput, PreparedItem},
    icons::glyph,
    prefs::{parse_download_threads, sanitize_download_rate, DOWNLOAD_THREADS_ERROR},
};
use bili_core::{
    AuthSnapshot, Availability, BatchSettings, ContentRef, CoreError, DownloadContext,
    DownloadSelection, ErrorCode, JobId, MergePolicy, Part, PartRef, QualityCatalog,
    SearchCategory, SidecarPolicy, SourceProject, SubtitleFormat, SubtitleSelection,
};
use gpui::{
    div, point, prelude::*, px, AnyElement, Context, Corner, Div, ElementId, Entity, FocusHandle,
    Focusable, KeyDownEvent, PathPromptOptions, ScrollHandle, SharedString, Stateful, Window,
};
use gpui_component::{
    button::Button,
    dialog::Dialog,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu, PopupMenuItem},
    radio::Radio,
    scroll::Scrollbar,
    select::{Select, SelectEvent, SelectItem, SelectState},
    switch::Switch,
    tooltip::Tooltip,
    Disableable, WindowExt,
};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, LazyLock},
};

static TABULAR_NUMERALS: LazyLock<gpui::FontFeatures> =
    LazyLock::new(|| gpui::FontFeatures(Arc::new(vec![("tnum".into(), 1)])));
const MAX_RATE_VALUE: f64 = 10_240.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RateUnit {
    KiBPerSec,
    MiBPerSec,
    GiBPerSec,
    Kbps,
    Mbps,
}

impl RateUnit {
    const ALL: [Self; 5] = [
        Self::KiBPerSec,
        Self::MiBPerSec,
        Self::GiBPerSec,
        Self::Kbps,
        Self::Mbps,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::KiBPerSec => "KiB/s",
            Self::MiBPerSec => "MiB/s",
            Self::GiBPerSec => "GiB/s",
            Self::Kbps => "kbps",
            Self::Mbps => "Mbps",
        }
    }

    fn preference_key(self) -> &'static str {
        match self {
            Self::KiBPerSec => "KiBPerSec",
            Self::MiBPerSec => "MiBPerSec",
            Self::GiBPerSec => "GiBPerSec",
            Self::Kbps => "Kbps",
            Self::Mbps => "Mbps",
        }
    }

    fn bytes_per_unit(self) -> f64 {
        match self {
            Self::KiBPerSec => 1_024.0,
            Self::MiBPerSec => 1_048_576.0,
            Self::GiBPerSec => 1_073_741_824.0,
            Self::Kbps => 125_000.0,
            Self::Mbps => 125_000_000.0,
        }
    }
}

impl SelectItem for RateUnit {
    type Value = Self;

    fn title(&self) -> SharedString {
        self.label().into()
    }

    fn value(&self) -> &Self::Value {
        self
    }
}

fn rate_bytes_per_sec(value: f64, unit: RateUnit) -> Option<u64> {
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    let bytes = value * unit.bytes_per_unit();
    // Float-to-integer casts saturate at u64::MAX.
    Some(bytes.max(1.0) as u64)
}

fn default_dialog_rate(mib: f64, unit_key: &str) -> (f64, RateUnit) {
    let unit = RateUnit::ALL
        .into_iter()
        .find(|unit| unit.preference_key() == unit_key)
        .unwrap_or(RateUnit::MiBPerSec);
    let value = mib * RateUnit::MiBPerSec.bytes_per_unit() / unit.bytes_per_unit();
    // Keep the saved limit when the preferred unit cannot represent it within the input range.
    if value <= MAX_RATE_VALUE {
        (value, unit)
    } else {
        (mib, RateUnit::MiBPerSec)
    }
}

fn common_category(categories: impl IntoIterator<Item = SearchCategory>) -> Option<SearchCategory> {
    let mut categories = categories.into_iter();
    let category = categories.next()?;
    (category != SearchCategory::All && categories.all(|other| other == category))
        .then_some(category)
}

#[derive(Clone)]
enum ReadRequest {
    Detail {
        input: String,
        clipboard: bool,
    },
    Prepare {
        inputs: Vec<PrepareInput>,
        profile: Option<String>,
        refresh: bool,
    },
}

impl ReadRequest {
    fn operation(self) -> Operation {
        match self {
            Self::Detail { input, .. } => Operation::Resolve(input),
            Self::Prepare {
                inputs,
                profile,
                refresh,
            } => Operation::Prepare {
                inputs,
                profile,
                refresh,
            },
        }
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
enum Account {
    #[default]
    Current,
    Anonymous,
    Profile(String),
}

impl Account {
    fn profile(&self, auth: Option<&AuthSnapshot>) -> Option<String> {
        match self {
            Self::Current => auth.and_then(|auth| auth.selected_profile.clone()),
            Self::Anonymous => None,
            Self::Profile(id) => Some(id.clone()),
        }
    }
}

struct ConfigRow {
    prepared: PreparedItem,
    selected: HashSet<PartRef>,
    quality: Option<u32>,
    fulfilled: bool,
}

impl ConfigRow {
    fn catalog(&self, part: &PartRef) -> Result<&QualityCatalog, String> {
        self.prepared
            .catalogs
            .iter()
            .find(|(r, _)| r == part)
            .ok_or_else(|| "尚未检查画质。".to_owned())?
            .1
            .as_ref()
            .map_err(backend::error_message)
    }

    fn selection(part: &Part, quality: Option<u32>, sidecars: SidecarPolicy) -> DownloadSelection {
        DownloadSelection {
            part: part.reference.clone(),
            title: String::new(),
            quality,
            video_representation: None,
            audio_representation: None,
            codec: None,
            dynamic_range: None,
            output: None,
            merge: MergePolicy::Automatic,
            sidecars,
            keep_temp: false,
        }
    }

    fn qualities(&self) -> Vec<u32> {
        let Some(catalog) = self
            .selected
            .iter()
            .next()
            .and_then(|part| self.catalog(part).ok())
        else {
            return Vec::new();
        };
        let mut ids = catalog
            .representations
            .iter()
            .filter(|rep| !rep.audio)
            .map(|rep| rep.quality)
            .collect::<Vec<_>>();
        ids.sort_unstable_by(|a, b| b.cmp(a));
        ids.dedup();
        ids.retain(|&id| self.check(Some(id)).is_ok());
        ids
    }

    fn check(&self, quality: Option<u32>) -> Result<Option<(u32, u32)>, String> {
        let mut dimensions = None;
        let mut remaining = self.selected.len();
        for part in self
            .prepared
            .item
            .parts
            .iter()
            .filter(|p| self.selected.contains(&p.reference))
        {
            let catalog = self
                .catalog(&part.reference)
                .map_err(|message| format!("第 {} 项：{message}", part.ordinal))?;
            let (video, _) = catalog
                .select(&Self::selection(part, quality, SidecarPolicy::default()))
                .map_err(|error| {
                    format!("第 {} 项：{}", part.ordinal, backend::error_message(&error))
                })?;
            let pair = video
                .width
                .zip(video.height)
                .filter(|&(w, h)| w > 0 && h > 0);
            if remaining == self.selected.len() {
                dimensions = pair;
            } else if dimensions != pair {
                dimensions = None;
            }
            remaining -= 1;
        }
        if remaining > 0 {
            return Err("分集已变化，请重新选择。".to_owned());
        }
        Ok(dimensions)
    }

    fn set_initial_quality(&mut self) {
        if self.quality.is_some() {
            return;
        }
        let choices = self.qualities();
        let Some(part) = self
            .prepared
            .item
            .parts
            .iter()
            .find(|p| self.selected.contains(&p.reference))
        else {
            return;
        };
        let Ok(catalog) = self.catalog(&part.reference) else {
            return;
        };
        let mut catalog = catalog.clone();
        catalog
            .representations
            .retain(|r| r.audio || choices.contains(&r.quality));
        self.quality = catalog
            .select(&Self::selection(part, None, SidecarPolicy::default()))
            .ok()
            .map(|(v, _)| v.quality);
    }
}

type Intent = Vec<(String, Vec<String>)>;

struct Config {
    intent: Intent,
    rows: Vec<ConfigRow>,
    directory: String,
    rate: String,
    threads: String,
    rate_unit: RateUnit,
    advanced: bool,
    save_default: bool,
    sidecars: SidecarPolicy,
    account: Account,
    catalog_profile: Option<String>,
    receipts: HashSet<JobId>,
    admitted: HashSet<PartRef>,
    message: Option<String>,
}

impl Config {
    fn intent(items: &[PreparedItem]) -> Intent {
        let mut intent: Intent = items
            .iter()
            .map(|item| {
                let mut parts = item
                    .selected
                    .iter()
                    .map(|p| format!("{}:{}", p.aid, p.cid))
                    .collect::<Vec<_>>();
                parts.sort_unstable();
                (reference_input(&item.item.reference), parts)
            })
            .collect();
        intent.sort_unstable();
        intent
    }

    fn new(intent: Intent, directory: String, rate: f64, rate_unit: RateUnit) -> Self {
        Self {
            intent,
            rows: Vec::new(),
            directory,
            rate: rate.to_string(),
            threads: String::new(),
            rate_unit,
            advanced: false,
            save_default: false,
            sidecars: SidecarPolicy::default(),
            account: Account::Current,
            catalog_profile: None,
            receipts: HashSet::new(),
            admitted: HashSet::new(),
            message: None,
        }
    }

    fn accept(
        &mut self,
        mut items: Vec<PreparedItem>,
        profile: Option<String>,
        admitted: HashSet<PartRef>,
    ) {
        let new_rows = self.rows.is_empty();
        if new_rows {
            self.rows = items
                .into_iter()
                .map(|prepared| ConfigRow {
                    selected: prepared.selected.iter().cloned().collect(),
                    prepared,
                    quality: None,
                    fulfilled: false,
                })
                .collect();
        } else {
            for row in &mut self.rows {
                let Some(index) = items
                    .iter()
                    .position(|item| item.item.reference == row.prepared.item.reference)
                else {
                    continue;
                };
                let prepared = items.swap_remove(index);
                row.selected
                    .retain(|r| prepared.item.parts.iter().any(|p| p.reference == *r));
                if row.fulfilled {
                    row.selected.extend(
                        prepared
                            .selected
                            .iter()
                            .filter(|p| self.admitted.contains(*p) && !admitted.contains(*p))
                            .cloned(),
                    );
                    row.fulfilled = row.selected.is_empty();
                }
                row.prepared = prepared;
            }
        }
        for row in &mut self.rows {
            let count = row.selected.len();
            row.selected.retain(|p| !admitted.contains(p));
            if count > 0 && row.selected.is_empty() {
                row.fulfilled = true;
            }
            row.set_initial_quality();
        }
        self.admitted = admitted;
        self.catalog_profile = profile;
    }

    fn matches(&self, items: &[PreparedItem]) -> bool {
        self.rows.len() == items.len()
            && self.rows.iter().zip(items).all(|(row, item)| {
                row.prepared.item.reference == item.item.reference
                    && item
                        .selected
                        .iter()
                        .filter(|p| !self.admitted.contains(*p))
                        .count()
                        == row.selected.len()
                    && item
                        .selected
                        .iter()
                        .all(|p| self.admitted.contains(p) || row.selected.contains(p))
            })
    }

    fn account_issue(&self, auth: Option<&AuthSnapshot>) -> Option<&'static str> {
        let profile = self.account.profile(auth);
        if let Some(id) = &profile {
            match auth.and_then(|a| a.profiles.iter().find(|p| p.id == *id)) {
                None => return Some("账号凭据已移除，请重新选择。"),
                Some(p) if p.validity == bili_core::auth::ProfileValidity::Expired => {
                    return Some("账号凭据已过期，请重新登录。")
                }
                _ => {}
            }
        }
        (profile != self.catalog_profile).then_some("账号已变化，请重新检查画质。")
    }

    fn chosen_count(&self) -> usize {
        self.rows.iter().map(|row| row.selected.len()).sum()
    }

    fn valid_rows(&self) -> bool {
        self.rows.iter().all(|row| {
            row.selected.is_empty() || row.quality.is_some_and(|q| row.check(Some(q)).is_ok())
        })
    }

    fn record_admission(&mut self, id: JobId, part: &PartRef) {
        for row in &mut self.rows {
            if row.selected.remove(part) && row.selected.is_empty() {
                row.fulfilled = true;
            }
        }
        self.admitted.insert(part.clone());
        self.receipts.insert(id);
    }

    fn requests(
        &self,
        profile: Option<String>,
        rate: f64,
        threads: &str,
        default_threads: u16,
    ) -> Option<Vec<AdmissionRequest>> {
        let threads = effective_download_threads(threads, default_threads)?;
        let batch = BatchSettings {
            id: format!("gui-{}", JobId::new()),
            rate_limit: rate_bytes_per_sec(rate, self.rate_unit),
        };
        let mut requests = Vec::with_capacity(self.chosen_count());
        for row in &self.rows {
            let item = &row.prepared.item;
            let source = item.source.as_ref();
            for part in item
                .parts
                .iter()
                .filter(|p| row.selected.contains(&p.reference))
            {
                requests.push(AdmissionRequest {
                    selection: DownloadSelection {
                        title: part_title(&item.title, &part.title),
                        ..ConfigRow::selection(part, row.quality, self.sidecars.clone())
                    },
                    context: DownloadContext {
                        project: Some(SourceProject {
                            reference: source.map_or(&item.reference, |s| &s.reference).clone(),
                            title: source.map_or(&item.title, |s| &s.title).clone(),
                            category: (row.prepared.category != SearchCategory::All)
                                .then_some(row.prepared.category)
                                .or_else(|| source.and_then(|s| s.category)),
                            cover: item.cover.clone(),
                            ordinal: part.ordinal,
                        }),
                        batch: Some(batch.clone()),
                        profile_id: profile.clone(),
                        download_threads: Some(threads),
                    },
                });
            }
        }
        Some(requests)
    }

    fn label(&self, id: u32) -> String {
        let catalogs = || {
            self.rows
                .iter()
                .flat_map(|r| &r.prepared.catalogs)
                .filter_map(|(_, result)| result.as_ref().ok())
        };
        if let Some(entry) = catalogs()
            .flat_map(|c| &c.advertised)
            .find(|entry| entry.id == id && !entry.label.trim().is_empty())
        {
            return entry.label.clone();
        }
        if let Some(rep) = catalogs()
            .flat_map(|c| &c.representations)
            .find(|v| !v.audio && v.quality == id)
        {
            return match (rep.width, rep.height) {
                (Some(w), Some(h)) if w > 0 && h > 0 => format!("{w} × {h}"),
                (_, Some(h)) if h > 0 => format!("{h}P"),
                _ => format!("画质 {id}"),
            };
        }
        format!("画质 {id}")
    }
}

pub(super) struct DiscoverView {
    open: bool,
    resolved: bool,
    admitted_count: Option<usize>,
    resolved_focus: FocusHandle,
    directory: Entity<InputState>,
    rate: Entity<InputState>,
    threads: Entity<InputState>,
    rate_unit: Entity<SelectState<Vec<RateUnit>>>,
    config_scroll: ScrollHandle,
    config: Option<Config>,
    config_drafts: HashMap<Intent, Config>,
    request: Option<ReadRequest>,
    retry: Option<ReadRequest>,
    cancelled: bool,
    submitting: bool,
    default_pending: Option<(SearchCategory, PathBuf)>,
    message: Option<String>,
}

impl DiscoverView {
    pub(super) fn new(window: &mut Window, cx: &mut Context<App>) -> Self {
        let directory = cx.new(|cx| InputState::new(window, cx).placeholder("输入绝对路径"));
        let rate = cx.new(|cx| InputState::new(window, cx).placeholder("0"));
        let threads = cx.new(|cx| InputState::new(window, cx).placeholder("留空用默认"));
        let rate_unit = cx.new(|cx| SelectState::new(RateUnit::ALL.to_vec(), None, window, cx));
        cx.subscribe(&rate_unit, |app, _, event, cx| {
            if let (Some(config), SelectEvent::Confirm(Some(unit))) =
                (&mut app.discover.config, event)
            {
                config.rate_unit = *unit;
                app.prefs.rate_unit = unit.preference_key().into();
                app.persist(cx);
                cx.notify();
            }
        })
        .detach();
        for input in [&directory, &rate, &threads] {
            cx.subscribe_in(input, window, |_, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            })
            .detach();
        }
        Self {
            open: false,
            resolved: false,
            admitted_count: None,
            resolved_focus: cx.focus_handle(),
            directory,
            rate,
            threads,
            rate_unit,
            config_scroll: ScrollHandle::new(),
            config: None,
            config_drafts: HashMap::new(),
            request: None,
            retry: None,
            cancelled: false,
            submitting: false,
            default_pending: None,
            message: None,
        }
    }
}

impl App {
    pub(super) fn new_download_open(&self) -> bool {
        self.discover.open
    }

    pub(super) fn show_new_download(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page != Page::Downloads || self.closing || window.has_active_dialog(cx) {
            return;
        }
        self.discover.admitted_count = None;
        self.open_download_dialog(window, cx);
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            if let Some(input) = clipboard_download_input(&text) {
                self.download_link.update(cx, |field, cx| {
                    field.set_value(input.to_owned(), window, cx);
                });
                self.resolve_download(input, false, cx);
            }
        }
        let app = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            if let Some(app) = app.upgrade() {
                let app = app.read(cx);
                if app.discover.open && !app.discover.resolved && !app.confirming_close {
                    app.download_link.read(cx).focus_handle(cx).focus(window);
                }
            }
        });
    }

    fn open_download_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.discover.open {
            return;
        }
        self.discover.open = true;
        self.queued_clipboard = None;
        let app = cx.weak_entity();
        window.open_dialog(cx, move |dialog, window, cx| {
            let Some(app) = app.upgrade() else {
                return dialog;
            };
            app.update(cx, |app, cx| app.download_dialog(dialog, window, cx))
        });
        cx.notify();
    }

    fn download_dialog(&self, dialog: Dialog, window: &Window, cx: &mut Context<Self>) -> Dialog {
        let p = self.palette();
        let close = cx.weak_entity();
        let dismissible = self.download_dialog_dismissible();
        dialog
            .title(
                row()
                    .justify_between()
                    .child("新建下载")
                    .when(dismissible, |title| {
                        title.child(
                            action(
                                cx,
                                p,
                                "download-close",
                                "",
                                false,
                                true,
                                |app, window, cx| app.close_download_dialog(window, cx),
                            )
                            .min_h(px(24.))
                            .w(px(24.))
                            .px_0()
                            .child(glyph("icons/close.svg", p.text))
                            .tooltip(|window, cx| Tooltip::new("关闭").build(window, cx)),
                        )
                    }),
            )
            .w(px(560.).min(window.viewport_size().width - px(48.)))
            .margin_top(px(24.))
            .p_4()
            .bg(p.canvas)
            .text_color(p.text)
            .overlay_closable(false)
            .keyboard(dismissible)
            .close_button(false)
            .on_ok(|_, _, _| false)
            .on_close(move |_, _, cx| {
                let _ = close.update(cx, |app, cx| app.reset_download_dialog(cx));
            })
            .child(if self.discover.resolved {
                self.render_config(window, p, cx)
            } else {
                self.render_download_input(p, cx)
            })
    }

    fn download_dialog_dismissible(&self) -> bool {
        !(self.pending && self.discover.submitting) && !self.native_picker_open
    }

    fn close_download_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.discover.open && !self.confirming_close && self.download_dialog_dismissible() {
            self.reset_download_dialog(cx);
            window.close_dialog(cx);
        }
    }

    pub(super) fn finish_new_download(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A quit confirmation can be above New on the dialog stack. Leave it
        // alone; if the user returns, collect will close New on the next pass.
        if self.discover.open
            && self.discover.admitted_count.is_some()
            && !self.closing
            && !self.confirming_close
            && self.download_dialog_dismissible()
        {
            self.close_download_dialog(window, cx);
            self.queue.reveal_admission();
            self.open_downloads(cx);
        }
    }

    fn reset_download_dialog(&mut self, cx: &mut Context<Self>) {
        if self.discover.request.is_some() {
            self.cancel(cx);
            // Reject a late result even when the backend cannot be interrupted.
            self.discover.cancelled = true;
        }
        if self.discover.resolved {
            self.save_config_draft(cx);
            if let Some(config) = &mut self.discover.config {
                config.save_default = false;
                config.message = None;
            }
        }
        self.discover.open = false;
        self.discover.resolved = false;
        self.discover.message = None;
        self.discover.retry = None;
        self.discover
            .config_scroll
            .set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn render_download_input(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let enabled = self.discover_available();
        column()
            .gap_3()
            .child(Input::new(&self.download_link).disabled(!enabled))
            .child(self.render_discover_status(p, cx))
            .child(
                row()
                    .justify_end()
                    .child(action(
                        cx,
                        p,
                        "config-back",
                        "取消",
                        false,
                        true,
                        |app, window, cx| {
                            app.close_download_dialog(window, cx);
                        },
                    ))
                    .child(action(
                        cx,
                        p,
                        "config-resolve",
                        "解析链接",
                        true,
                        enabled && !self.download_link.read(cx).value().trim().is_empty(),
                        |app, _, cx| {
                            let link = app.download_link.read(cx).value();
                            app.resolve_download(&link, false, cx);
                        },
                    )),
            )
    }

    pub(super) fn discover_available(&self) -> bool {
        self.ready && !self.pending && !self.closing && self.awaiting_snapshot.is_empty()
    }

    pub(super) fn resolve_download(&mut self, text: &str, clipboard: bool, cx: &mut Context<Self>) {
        let input = if clipboard {
            let Some(input) = clipboard_download_input(text) else {
                return;
            };
            input
        } else {
            text.trim()
        };
        if input.is_empty() || (self.discover.open && clipboard) {
            return;
        }
        if !self.discover_available() || self.page != Page::Downloads {
            if clipboard {
                self.queued_clipboard = Some(input.to_owned());
            }
            return;
        }
        self.discover_read(
            ReadRequest::Detail {
                input: input.to_owned(),
                clipboard,
            },
            cx,
        );
    }

    fn discover_read(&mut self, request: ReadRequest, cx: &mut Context<Self>) {
        if !self.discover_available() {
            return;
        }
        self.discover.cancelled = false;
        self.discover.admitted_count = None;
        self.discover.retry = None;
        self.discover.message = None;
        self.request(request.clone().operation(), cx);
        if self.pending {
            self.discover.request = Some(request);
        } else {
            self.discover.retry = Some(request);
        }
    }

    pub(super) fn discover_cancelled(&mut self) {
        let d = &mut self.discover;
        d.cancelled = d.request.is_some() || d.submitting;
        if matches!(d.request, Some(ReadRequest::Detail { .. })) {
            d.request = None;
        }
        if d.cancelled && !d.submitting {
            d.message = Some("已取消，保留原有内容。".to_owned());
        }
    }

    pub(super) fn discard_late_details(&mut self) {
        self.discover.request = None;
        self.discover.cancelled = false;
    }

    pub(super) fn discover_failed(&mut self, error: &CoreError) -> bool {
        let d = &mut self.discover;
        let request = d.request.take();
        d.default_pending = None;
        let submitting = std::mem::take(&mut d.submitting);
        if std::mem::take(&mut d.cancelled) && !submitting {
            return true;
        }
        if request.is_none() && !submitting {
            return false;
        }
        if error.code == ErrorCode::InvalidInput
            && matches!(
                request,
                Some(ReadRequest::Detail {
                    clipboard: true,
                    ..
                })
            )
        {
            return true;
        }
        let mut message = backend::error_message(error);
        if let Some(hint) = backend::error_hint(error) {
            message.push_str(" · ");
            message.push_str(&hint);
        }
        d.message = Some(message);
        if error.code != ErrorCode::Cancelled {
            d.retry = request;
        }
        self.page == Page::Downloads
    }

    pub(super) fn discover_outcome(
        &mut self,
        outcome: Outcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Outcome> {
        let d = &mut self.discover;
        match outcome {
            Outcome::Detail(item) => {
                d.request = None;
                if std::mem::take(&mut d.cancelled) {
                    return None;
                }
                if item.parts.is_empty() {
                    d.message = Some("此内容暂无可下载分集。".to_owned());
                    return None;
                }
                let category = item
                    .source
                    .as_ref()
                    .and_then(|source| source.category)
                    .unwrap_or(SearchCategory::All);
                // Core narrows ?p= and episode links to their explicit part. Prepare
                // from the canonical reference with that selection carried forward.
                let parts = match item.parts.as_slice() {
                    [part] => vec![part.reference.clone()],
                    _ => Vec::new(),
                };
                self.prepare(
                    vec![PrepareInput {
                        input: reference_input(&item.reference),
                        parts: Some(parts),
                        category,
                    }],
                    cx,
                );
            }
            Outcome::Prepared {
                items,
                profile,
                refresh,
            } => {
                d.request = None;
                if std::mem::take(&mut d.cancelled) {
                    return None;
                }
                let mut admitted: HashSet<_> = self
                    .snapshot
                    .jobs
                    .iter()
                    .filter_map(|j| j.plan.as_ref().map(|p| p.part.clone()))
                    .collect();
                if refresh {
                    if let Some(config) = &d.config {
                        admitted.extend(config.admitted.iter().cloned());
                    }
                }
                if !refresh {
                    let d = &mut self.discover;
                    let intent = Config::intent(&items);
                    let reuse = d
                        .config
                        .as_ref()
                        .is_some_and(|config| config.intent == intent || config.matches(&items));
                    if !reuse {
                        if let Some(previous) = d.config.take() {
                            d.config_drafts.insert(previous.intent.clone(), previous);
                        }
                        let draft = d.config_drafts.remove(&intent);
                        self.discover.config = Some(draft.unwrap_or_else(|| {
                            let directory = common_category(items.iter().map(|item| item.category))
                                .and_then(|category| self.category_output(category))
                                .unwrap_or(&self.output);
                            let (rate, unit) = default_dialog_rate(
                                sanitize_download_rate(self.prefs.default_download_rate_mib),
                                &self.prefs.rate_unit,
                            );
                            Config::new(intent, directory.display().to_string(), rate, unit)
                        }));
                    }
                    let d = &mut self.discover;
                    if let Some(config) = &d.config {
                        d.directory.update(cx, |input, cx| {
                            input.set_value(config.directory.clone(), window, cx)
                        });
                        d.rate.update(cx, |input, cx| {
                            input.set_value(config.rate.clone(), window, cx)
                        });
                        d.threads.update(cx, |input, cx| {
                            input.set_value(config.threads.clone(), window, cx)
                        });
                        d.rate_unit.update(cx, |select, cx| {
                            select.set_selected_value(&config.rate_unit, window, cx);
                        });
                    }
                    d.config_scroll.set_offset(point(px(0.), px(0.)));
                    if !self.confirming_close && !self.closing {
                        self.discover.resolved = true;
                        self.download_link
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        self.open_download_dialog(window, cx);
                        self.discover.resolved_focus.focus(window);
                    }
                }
                if let Some(config) = self.discover.config.as_mut() {
                    let verification_required = !refresh
                        && items
                            .iter()
                            .flat_map(|item| &item.catalogs)
                            .any(|(_, result)| {
                                result.as_ref().is_err_and(|error| {
                                    error.code == ErrorCode::VerificationRequired
                                })
                            });
                    config.accept(items, profile, admitted);
                    if !refresh
                        && !verification_required
                        && config.catalog_profile != config.account.profile(self.auth.as_ref())
                    {
                        self.refresh_config(cx);
                    }
                }
            }
            Outcome::Enqueued {
                receipts,
                cancelled,
                error,
            } => {
                if !std::mem::take(&mut d.submitting) {
                    return None;
                }
                d.cancelled = false;
                d.request = None;
                let default = d.default_pending.take();
                let count = receipts.len();
                // These are admission results, not the subsequent download outcome.
                d.admitted_count = (count > 0 && !cancelled && error.is_none()).then_some(count);
                self.awaiting_snapshot.extend(
                    receipts
                        .iter()
                        .filter(|receipt| {
                            !self.snapshot.jobs.iter().any(|job| job.id == receipt.id)
                        })
                        .map(|receipt| receipt.id),
                );
                if let Some((category, directory)) = default.filter(|_| count > 0) {
                    self.set_category_output(category, directory, cx);
                }
                let d = &mut self.discover;
                if let Some(config) = &mut d.config {
                    for receipt in receipts {
                        config.record_admission(receipt.id, &receipt.plan.part);
                    }
                    config.message = if count > 0 && (cancelled || error.is_some()) {
                        Some(format!("已添加 {count} 项；未添加的分集保留，可继续提交。"))
                    } else if cancelled {
                        Some("已取消，未创建新任务。".into())
                    } else {
                        None
                    };
                    d.message = error.map(|error| error.message());
                }
            }
            other => return Some(other),
        }
        cx.notify();
        None
    }

    fn prepare(&mut self, inputs: Vec<PrepareInput>, cx: &mut Context<Self>) {
        let profile = Account::Current.profile(self.auth.as_ref());
        self.discover_read(
            ReadRequest::Prepare {
                inputs,
                profile,
                refresh: false,
            },
            cx,
        );
    }

    fn refresh_config(&mut self, cx: &mut Context<Self>) {
        let Some(config) = &self.discover.config else {
            return;
        };
        let profile = config.account.profile(self.auth.as_ref());
        let inputs = config
            .rows
            .iter()
            .map(|r| PrepareInput {
                input: reference_input(&r.prepared.item.reference),
                parts: Some(r.selected.iter().cloned().collect()),
                category: r.prepared.category,
            })
            .collect();
        self.discover_read(
            ReadRequest::Prepare {
                inputs,
                profile,
                refresh: true,
            },
            cx,
        );
    }

    fn submit_config(&mut self, cx: &mut Context<Self>) {
        if !self.discover_available() {
            return;
        }
        let d = &mut self.discover;
        let Some(config) = &mut d.config else {
            return;
        };
        let output_dir = PathBuf::from(d.directory.read(cx).value().as_ref());
        let rate = rate_value(d.rate.read(cx).value().as_ref());
        if !output_dir.is_absolute()
            || config.chosen_count() == 0
            || !config.valid_rows()
            || config.account_issue(self.auth.as_ref()).is_some()
        {
            return;
        }
        let Some(rate) = rate else {
            return;
        };
        let Some(selections) = config.requests(
            config.account.profile(self.auth.as_ref()),
            rate,
            d.threads.read(cx).value().as_ref(),
            self.prefs.default_download_threads,
        ) else {
            return;
        };
        config.message = None;
        d.message = None;
        d.retry = None;
        d.cancelled = false;
        let default = if config.save_default {
            common_category(config.rows.iter().map(|row| row.prepared.category))
                .map(|category| (category, output_dir.clone()))
        } else {
            None
        };
        self.request(
            Operation::Enqueue {
                selections,
                output_dir,
            },
            cx,
        );
        self.discover.submitting = self.pending;
        self.discover.default_pending = default.filter(|_| self.pending);
    }

    fn save_config_draft(&mut self, cx: &mut Context<Self>) {
        let d = &mut self.discover;
        if let Some(config) = &mut d.config {
            config.directory = d.directory.read(cx).value().to_string();
            config.rate = d.rate.read(cx).value().to_string();
            config.threads = d.threads.read(cx).value().to_string();
        }
        d.message = None;
        d.retry = None;
    }
}

impl App {
    fn render_config(&self, window: &Window, p: Palette, cx: &mut Context<Self>) -> Div {
        let d = &self.discover;
        let Some(config) = &d.config else {
            return div();
        };
        let enabled = self.discover_available();
        let auth = self.auth.as_ref();
        let account_issue = config.account_issue(auth);
        let directory = d.directory.read(cx).value();
        let path_ok = std::path::Path::new(directory.as_ref()).is_absolute();
        let rate = rate_value(d.rate.read(cx).value().as_ref());
        let threads = effective_download_threads(
            d.threads.read(cx).value().as_ref(),
            self.prefs.default_download_threads,
        );
        let count = config.chosen_count();
        let accounts = |cx: &mut Context<Self>| {
            let mut accounts = row()
                .child(action(
                    cx,
                    p,
                    "config-current",
                    "跟随当前账号",
                    config.account == Account::Current,
                    enabled,
                    |app, _, cx| app.choose_batch_account(Account::Current, cx),
                ))
                .child(action(
                    cx,
                    p,
                    "config-anonymous",
                    "匿名",
                    config.account == Account::Anonymous,
                    enabled,
                    |app, _, cx| app.choose_batch_account(Account::Anonymous, cx),
                ));
            if let Some(auth) = auth {
                accounts =
                    accounts.children(auth.profiles.iter().enumerate().map(|(index, profile)| {
                        let account = Account::Profile(profile.id.clone());
                        action(
                            cx,
                            p,
                            ("config-profile", index),
                            profile.account.name.clone(),
                            config.account == account,
                            enabled,
                            move |app, _, cx| app.choose_batch_account(account.clone(), cx),
                        )
                    }));
            }
            accounts
        };
        let advanced = action(cx, p, "config-advanced", "", false, true, |app, _, cx| {
            if let Some(config) = &mut app.discover.config {
                config.advanced = !config.advanced;
                if config.advanced {
                    app.discover.config_scroll.scroll_to_top_of_item(1);
                } else {
                    app.discover.config_scroll.set_offset(point(px(0.), px(0.)));
                }
                cx.notify();
            }
        })
        .w_full()
        .flex_shrink_0()
        .gap_2()
        .justify_between()
        .child(div().flex_shrink_0().child("高级配置"))
        .when(!config.advanced, |el| {
            let limit = match rate {
                Some(0.0) => "不限速".to_owned(),
                Some(value) => format!("限速 {} {}", value, config.rate_unit.label()),
                None => "限速无效".to_owned(),
            };
            let threads = threads
                .map(|value| format!("{value} 线程"))
                .unwrap_or_else(|| "线程数无效".to_owned());
            el.child(
                muted(format!("{limit} · {threads}"), p)
                    .min_w_0()
                    .flex_1()
                    .whitespace_nowrap()
                    .text_right()
                    .text_ellipsis(),
            )
        })
        .child(glyph(
            if config.advanced {
                "icons/chevron-down.svg"
            } else {
                "icons/chevron-right.svg"
            },
            p.muted,
        ));
        let destination = column()
            .flex_shrink_0()
            .gap_2()
            .child(
                form_row("保存到")
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&d.directory).disabled(!enabled)),
                    )
                    .child(
                        action(
                            cx,
                            p,
                            "config-pick-dir",
                            "选择目录",
                            false,
                            enabled && !self.native_picker_open,
                            |app, window, cx| app.pick_config_directory(window, cx),
                        )
                        .h_8()
                        .min_h_8()
                        .flex_shrink_0(),
                    ),
            )
            .when(!path_ok, |el| {
                el.child(warning("请输入绝对路径。", p).ml(px(FORM_CONTROL_OFFSET)))
            })
            .child(
                Switch::new("config-default-dir")
                    .ml(px(FORM_CONTROL_OFFSET))
                    .label("设为此分类默认路径")
                    .checked(config.save_default)
                    .disabled(
                        !enabled
                            || common_category(config.rows.iter().map(|row| row.prepared.category))
                                .is_none(),
                    )
                    .on_click(cx.listener(|app, checked, _, cx| {
                        if let Some(config) = &mut app.discover.config {
                            config.save_default = *checked;
                            cx.notify();
                        }
                    })),
            );
        let advanced_fields = config.advanced.then(|| {
            column()
                .gap_2()
                .child(
                    form_row("限速")
                        .child(
                            div()
                                .w(px(104.))
                                .child(Input::new(&d.rate).disabled(!enabled)),
                        )
                        .child(
                            div()
                                .w(px(96.))
                                .child(Select::new(&d.rate_unit).disabled(!enabled)),
                        )
                        .child(muted("0 = 不限速", p)),
                )
                .when(rate.is_none(), |el| {
                    el.child(
                        warning(format!("请输入 0–{MAX_RATE_VALUE} 之间的数字。"), p)
                            .ml(px(FORM_CONTROL_OFFSET)),
                    )
                })
                .child(
                    form_row("下载线程数")
                        .child(
                            div()
                                .w(px(104.))
                                .child(Input::new(&d.threads).disabled(!enabled)),
                        )
                        .child(muted(
                            format!("默认 {} 线程", self.prefs.default_download_threads),
                            p,
                        )),
                )
                .when(threads.is_none(), |el| {
                    el.child(warning(DOWNLOAD_THREADS_ERROR, p).ml(px(FORM_CONTROL_OFFSET)))
                })
                .child(destination)
                .child(
                    form_row("附件")
                        .child(
                            Switch::new("config-subtitles")
                                .label("字幕")
                                .checked(config.sidecars.subtitles != SubtitleSelection::None)
                                .disabled(!enabled)
                                .on_click(cx.listener(|app, checked, _, cx| {
                                    if let Some(config) = &mut app.discover.config {
                                        config.sidecars.subtitles = if *checked {
                                            SubtitleSelection::All
                                        } else {
                                            SubtitleSelection::None
                                        };
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(
                            Switch::new("config-danmaku")
                                .label("弹幕")
                                .checked(config.sidecars.danmaku)
                                .disabled(!enabled)
                                .on_click(cx.listener(|app, checked, _, cx| {
                                    if let Some(config) = &mut app.discover.config {
                                        config.sidecars.danmaku = *checked;
                                        cx.notify();
                                    }
                                })),
                        ),
                )
                .when(config.sidecars.subtitles != SubtitleSelection::None, |el| {
                    el.child(
                        form_row("字幕格式").children(
                            [
                                (SubtitleFormat::Srt, "config-subtitle-srt", "SRT"),
                                (SubtitleFormat::Ass, "config-subtitle-ass", "ASS"),
                            ]
                            .into_iter()
                            .map(|(format, id, label)| {
                                Radio::new(id)
                                    .label(label)
                                    .checked(config.sidecars.subtitle_format == format)
                                    .disabled(!enabled)
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        if let Some(config) = &mut app.discover.config {
                                            config.sidecars.subtitle_format = format;
                                            cx.notify();
                                        }
                                    }))
                            }),
                        ),
                    )
                })
                .child("下载账号")
                .child(accounts(cx))
                .child(action(
                    cx,
                    p,
                    "config-recheck",
                    "重新检查画质",
                    false,
                    enabled,
                    |app, _, cx| app.refresh_config(cx),
                ))
                .into_any_element()
        });
        let mut content = column().gap_3();
        if config.rows.len() > 1 {
            let qualities = config
                .rows
                .iter()
                .flat_map(ConfigRow::qualities)
                .collect::<BTreeSet<_>>();
            content = content.child(
                column()
                    .gap_2()
                    .child("批量画质")
                    .child(row().children(qualities.into_iter().rev().enumerate().map(
                        |(index, quality)| {
                            let selected = count > 0
                                && config
                                    .rows
                                    .iter()
                                    .filter(|r| !r.selected.is_empty())
                                    .all(|r| r.quality == Some(quality));
                            action(
                                cx,
                                p,
                                ("batch-quality", index),
                                config.label(quality),
                                selected,
                                enabled,
                                move |app, _, cx| {
                                    if let Some(config) = &mut app.discover.config {
                                        for row in &mut config.rows {
                                            if !row.selected.is_empty() {
                                                row.quality = Some(quality);
                                            }
                                        }
                                    }
                                    cx.notify();
                                },
                            )
                        },
                    )))
                    .child(muted("批量选择后，仍可为每个内容单独调整画质。", p)),
            );
        }
        let mut valid = true;
        for (index, item) in config.rows.iter().enumerate() {
            let qualities = item.qualities();
            valid &=
                item.selected.is_empty() || item.quality.is_some_and(|id| qualities.contains(&id));
            content = content.child(self.config_row(index, item, config, qualities, p, cx));
        }
        let can_submit = enabled
            && count > 0
            && valid
            && account_issue.is_none()
            && path_ok
            && rate.is_some()
            && threads.is_some();
        column()
            .track_focus(&d.resolved_focus)
            .h(px(376.).min(window.viewport_size().height - px(144.)))
            .min_h_0()
            .w_full()
            .font(gpui::Font {
                features: TABULAR_NUMERALS.clone(),
                ..window.text_style().font()
            })
            .gap_2()
            .child(scroll(
                "config-scroll",
                &d.config_scroll,
                [content.into_any_element(), advanced.into_any_element()]
                    .into_iter()
                    .chain(advanced_fields),
                p,
            ))
            .when_some(
                account_issue.filter(|_| d.message.is_none()),
                |el, message| el.child(warning(message, p).flex_shrink_0()),
            )
            .when_some(config.message.clone(), |el, message| {
                el.child(muted(message, p).flex_shrink_0())
            })
            .when(
                config.message.is_none() && !config.receipts.is_empty(),
                |el| {
                    el.child(
                        muted(format!("已添加 {} 项", config.receipts.len()), p).flex_shrink_0(),
                    )
                },
            )
            .child(self.render_discover_status(p, cx).flex_shrink_0())
            .child(
                row()
                    .justify_end()
                    .flex_shrink_0()
                    .child(action(
                        cx,
                        p,
                        "config-back",
                        "取消",
                        false,
                        self.download_dialog_dismissible(),
                        |app, window, cx| app.close_download_dialog(window, cx),
                    ))
                    .child(action(
                        cx,
                        p,
                        "config-submit",
                        "下载",
                        true,
                        can_submit,
                        |app, _, cx| app.submit_config(cx),
                    )),
            )
    }

    fn config_row(
        &self,
        index: usize,
        item: &ConfigRow,
        config: &Config,
        qualities: Vec<u32>,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let enabled = self.discover_available();
        let count = item.selected.len();
        let quality_choices = qualities
            .into_iter()
            .map(|id| (id, config.label(id), item.quality == Some(id)))
            .collect::<Vec<_>>();
        let has_qualities = !quality_choices.is_empty();
        let app = cx.weak_entity();
        let mut body = column()
            .gap_2()
            .id(("config-item", index))
            .child(
                row()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .line_clamp(2)
                            .text_ellipsis()
                            .overflow_hidden()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(item.prepared.item.title.clone()),
                    )
                    .child(
                        muted(
                            format!(
                                "{} · 共 {} 集",
                                category_label(item.prepared.category),
                                item.prepared.item.parts.len()
                            ),
                            p,
                        )
                        .flex_shrink_0()
                        .whitespace_nowrap(),
                    ),
            )
            .child(
                row()
                    .justify_end()
                    .child(div().flex_1().child("选集"))
                    .child(action(
                        cx,
                        p,
                        "config-all",
                        "全选",
                        false,
                        enabled,
                        move |app, _, cx| {
                            if let Some(config) = &mut app.discover.config {
                                let item = &mut config.rows[index];
                                item.selected = item
                                    .prepared
                                    .item
                                    .parts
                                    .iter()
                                    .filter(|p| !config.admitted.contains(&p.reference))
                                    .map(|p| p.reference.clone())
                                    .collect();
                                item.set_initial_quality();
                            }
                            cx.notify();
                        },
                    ))
                    .child(action(
                        cx,
                        p,
                        "config-invert",
                        "反选",
                        false,
                        enabled,
                        move |app, _, cx| {
                            if let Some(config) = &mut app.discover.config {
                                let item = &mut config.rows[index];
                                item.selected = item
                                    .prepared
                                    .item
                                    .parts
                                    .iter()
                                    .filter(|part| {
                                        !config.admitted.contains(&part.reference)
                                            && !item.selected.contains(&part.reference)
                                    })
                                    .map(|part| part.reference.clone())
                                    .collect();
                                item.set_initial_quality();
                            }
                            cx.notify();
                        },
                    )),
            )
            .child(
                row()
                    // Seven 62px cells plus six 6px gaps; wrap sooner on narrow windows.
                    .max_w(px(470.))
                    .gap(px(6.))
                    .children(item.prepared.item.parts.iter().enumerate().map(
                        |(part_index, part)| {
                            let selected = item.selected.contains(&part.reference);
                            let part_ref = part.reference.clone();
                            let admitted = config.admitted.contains(&part.reference);
                            let status = if admitted {
                                Some("已在下载队列".to_owned())
                            } else {
                                match item.catalog(&part.reference) {
                                    Err(error) => Some(error),
                                    Ok(catalog) => {
                                        if selected {
                                            let dimensions: BTreeSet<_> = catalog
                                                .representations
                                                .iter()
                                                .filter(|rep| {
                                                    !rep.audio && Some(rep.quality) == item.quality
                                                })
                                                .filter_map(|rep| rep.width.zip(rep.height))
                                                .filter(|(w, h)| *w > 0 && *h > 0)
                                                .collect();
                                            if let Some((w, h)) =
                                                dimensions.first().filter(|_| dimensions.len() == 1)
                                            {
                                                Some(format!("{w} × {h}"))
                                            } else {
                                                let unavailable = catalog
                                                    .advertised
                                                    .iter()
                                                    .filter(|entry| {
                                                        Availability::Obtainable
                                                            != entry.availability
                                                            && !entry.label.is_empty()
                                                    })
                                                    .map(|entry| {
                                                        format!(
                                                            "{}：{}",
                                                            entry.label,
                                                            availability_label(entry.availability)
                                                        )
                                                    })
                                                    .collect::<Vec<_>>();
                                                (!unavailable.is_empty()).then(|| {
                                                    format!(
                                                        "不可选档位 · {}",
                                                        unavailable.join(" · ")
                                                    )
                                                })
                                            }
                                        } else {
                                            None
                                        }
                                    }
                                }
                            };
                            let caption = part_caption(part);
                            let tooltip = SharedString::from(match status {
                                Some(status) => format!("{caption} · {status}"),
                                None => caption,
                            });
                            action(
                                cx,
                                p,
                                ("config-part", part_index),
                                format!("{:02}", part.ordinal),
                                selected || admitted,
                                enabled && !admitted,
                                move |app, _, cx| {
                                    if let Some(config) = &mut app.discover.config {
                                        let item = &mut config.rows[index];
                                        toggle(&mut item.selected, &part_ref);
                                        item.set_initial_quality();
                                    }
                                    cx.notify();
                                },
                            )
                            .flex_shrink_0()
                            .w(px(62.))
                            .h(px(28.))
                            .min_h(px(28.))
                            .px_0()
                            .when((!enabled && selected) || admitted, |cell| {
                                cell.bg(p.accent)
                                    .text_color(p.on_accent)
                                    .border_color(p.accent)
                            })
                            .when(admitted, |cell| cell.opacity(0.65))
                            .tooltip(move |window, cx| {
                                Tooltip::new(tooltip.clone()).build(window, cx)
                            })
                        },
                    )),
            )
            .child(
                row()
                    .justify_between()
                    .child(muted(
                        format!(
                            "已选 {count} 集 · 整季 {} 集",
                            item.prepared.item.parts.len()
                        ),
                        p,
                    ))
                    .child(
                        Button::new(("config-quality", index))
                            .label(match item.quality {
                                Some(id) => format!("画质 {}", config.label(id)),
                                None => "选择画质".to_owned(),
                            })
                            .child(glyph("icons/chevron-down.svg", p.muted))
                            .disabled(!enabled || !has_qualities)
                            .dropdown_menu_with_anchor(Corner::TopRight, move |menu, _, _| {
                                quality_choices
                                    .iter()
                                    .fold(menu, |menu, (id, label, checked)| {
                                        let id = *id;
                                        let app = app.clone();
                                        menu.item(
                                            PopupMenuItem::new(label.clone())
                                                .checked(*checked)
                                                .on_click(move |_, _, cx| {
                                                    let _ = app.update(cx, |app, cx| {
                                                        if app.discover_available() {
                                                            if let Some(config) =
                                                                &mut app.discover.config
                                                            {
                                                                config.rows[index].quality =
                                                                    Some(id);
                                                            }
                                                            cx.notify();
                                                        }
                                                    });
                                                }),
                                        )
                                    })
                            }),
                    ),
            );
        if count > 0 {
            body = match item.quality {
                Some(quality) => match item.check(Some(quality)) {
                    Ok(Some((w, h))) => body.child(muted(format!("视频尺寸：{w} × {h}"), p)),
                    Err(error) => body.child(warning(
                        format!(
                            "{} · {error}；请选择其他画质或取消勾选此项。",
                            config.label(quality)
                        ),
                        p,
                    )),
                    Ok(None) => body,
                },
                None => body.child(warning(
                    "所选分集没有共同可下载的画质，请调整分集或账号。",
                    p,
                )),
            };
        }
        body
    }

    fn choose_batch_account(&mut self, account: Account, cx: &mut Context<Self>) {
        let Some(config) = &mut self.discover.config else {
            return;
        };
        if config.account != account {
            config.account = account;
            self.refresh_config(cx);
        }
    }

    fn pick_config_directory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.native_picker_open = true;
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择保存目录".into()),
        });
        let directory = self.discover.directory.clone();
        cx.spawn_in(window, async move |app, cx| {
            let picked = picked.await;
            let _ = cx.update(|window, cx| {
                let _ = app.update(cx, |app, cx| {
                    app.native_picker_open = false;
                    match picked {
                        Ok(Ok(Some(paths))) => {
                            if let Some(path) = paths.first() {
                                directory.update(cx, |input, cx| {
                                    input.set_value(path.display().to_string(), window, cx)
                                });
                            }
                        }
                        Ok(Ok(None)) => {}
                        _ => {
                            app.discover.message =
                                Some("无法打开目录选择器，请直接输入保存目录。".to_owned());
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(super) fn discover_status(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        if self.discover.open {
            return div();
        }
        self.render_discover_status(p, cx)
    }

    fn render_discover_status(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let enabled = self.discover_available();
        let d = &self.discover;
        row()
            .flex_shrink_0()
            .when_some(d.admitted_count, |el, count| {
                let message = if self.ready && !self.awaiting_snapshot.is_empty() {
                    format!("已收下 {count} 项，正在同步下载队列…")
                } else {
                    format!("已添加 {count} 项到下载队列。")
                };
                el.child(muted(message, p))
            })
            .when_some(d.message.clone(), |el, message| {
                el.child(warning(message, p).w_full())
            })
            .when_some(d.retry.clone(), |el, retry| {
                el.child(action(
                    cx,
                    p,
                    "discover-retry",
                    "重试",
                    false,
                    enabled,
                    move |app, _, cx| app.discover_read(retry.clone(), cx),
                ))
            })
            .when(
                self.pending && (d.request.is_some() || d.submitting || d.cancelled),
                |el| {
                    let label = match &d.request {
                        Some(ReadRequest::Detail { .. }) => "正在加载详情…",
                        Some(ReadRequest::Prepare { .. }) => "正在检查可用画质…",
                        None => "正在处理…",
                    };
                    let elapsed = self
                        .pending_since
                        .map_or(0, |started| started.elapsed().as_secs());
                    el.child(muted(format!("{label}  {elapsed} 秒"), p))
                        .child(action(
                            cx,
                            p,
                            "discover-cancel",
                            "停止",
                            false,
                            !d.cancelled,
                            |app, _, cx| app.cancel(cx),
                        ))
                },
            )
    }
}

fn column() -> Div {
    div().flex().flex_col().min_w_0()
}
fn row() -> Div {
    div().flex().flex_wrap().items_center().gap_2().min_w_0()
}
const FORM_LABEL_WIDTH: f32 = 80.;
const FORM_CONTROL_OFFSET: f32 = FORM_LABEL_WIDTH + 8.;

fn form_row(label: &'static str) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .min_h_8()
        .min_w_0()
        .child(
            div()
                .w(px(FORM_LABEL_WIDTH))
                .flex_shrink_0()
                .whitespace_nowrap()
                .child(label),
        )
}
fn muted(text: impl Into<SharedString>, p: Palette) -> Div {
    div().text_sm().text_color(p.muted).child(text.into())
}
fn warning(text: impl Into<SharedString>, p: Palette) -> Div {
    div().text_sm().text_color(p.danger).child(text.into())
}

fn action(
    cx: &mut Context<App>,
    p: Palette,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    primary: bool,
    enabled: bool,
    handler: impl Fn(&mut App, &mut Window, &mut Context<App>) + 'static,
) -> Stateful<Div> {
    action_button(id, label, p, primary, enabled).when(enabled, |button| {
        button.on_click(cx.listener(move |app, _, window, cx| handler(app, window, cx)))
    })
}

fn scroll(
    id: &'static str,
    handle: &ScrollHandle,
    children: impl IntoIterator<Item = AnyElement>,
    p: Palette,
) -> Div {
    let keyboard = handle.clone();
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .child(
            div()
                .id(id)
                .size_full()
                .flex()
                .flex_col()
                .gap_3()
                .overflow_y_scroll()
                .track_scroll(handle)
                .focusable()
                .tab_stop(true)
                .focus(move |style| style.border_1().border_color(p.accent))
                .on_key_down(move |event: &KeyDownEvent, window, cx| {
                    let direction = match event.keystroke.key.as_str() {
                        "pageup" => 1.,
                        "pagedown" => -1.,
                        _ => return,
                    };
                    let mut offset = keyboard.offset();
                    offset.y = (offset.y + keyboard.bounds().size.height * direction)
                        .clamp(-keyboard.max_offset().height, px(0.));
                    keyboard.set_offset(offset);
                    window.refresh();
                    cx.stop_propagation();
                })
                .pr_3()
                .children(children),
        )
        .child(Scrollbar::vertical(handle))
}

fn reference_input(reference: &ContentRef) -> String {
    match reference {
        ContentRef::Video(id) => format!("av{id}"),
        ContentRef::Bangumi(id) => format!("ss{id}"),
        ContentRef::Episode(id) => format!("ep{id}"),
    }
}

fn category_label(category: SearchCategory) -> &'static str {
    match category {
        SearchCategory::All => "全部类型",
        SearchCategory::Video => "视频",
        SearchCategory::Bangumi => "番剧",
        SearchCategory::Film => "影视",
    }
}

fn availability_label(availability: Availability) -> &'static str {
    match availability {
        Availability::Obtainable => "可下载",
        Availability::LoginRequired => "需登录",
        Availability::EntitlementRequired => "需会员权限",
        Availability::RegionRestricted => "地区受限",
        Availability::PreviewOnly => "仅试看",
        Availability::Unknown => "可用性未知",
        Availability::Unavailable => "不可用",
    }
}

fn duration(ms: Option<u64>) -> String {
    match ms.map(|ms| ms / 1000) {
        Some(s) if s >= 3600 => format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60),
        Some(s) => format!("{}:{:02}", s / 60, s % 60),
        None => "时长未知".to_owned(),
    }
}

fn part_title(video: &str, part: &str) -> String {
    let video = video.trim();
    let part = part.trim();
    if part.is_empty() || video.contains(part) {
        video.to_owned()
    } else if part.contains(video) {
        part.to_owned()
    } else {
        format!("{video} - {part}")
    }
}

fn part_caption(part: &Part) -> String {
    let preview = if part.preview { " · 仅试看" } else { "" };
    format!(
        "{:02}  {} · {}{preview}",
        part.ordinal,
        part.title,
        duration(part.duration_ms)
    )
}

fn clipboard_download_input(text: &str) -> Option<&str> {
    let text = text.trim();
    if text.is_empty()
        || text.len() > 2048
        || text
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return None;
    }
    let supported = if let Some((scheme, rest)) = text.split_once("://") {
        // Only check the literal authority here. Core parses and resolves the original link.
        let host = rest.split(['/', '?', '#']).next()?;
        scheme.eq_ignore_ascii_case("https")
            && [
                "bilibili.com",
                "www.bilibili.com",
                "m.bilibili.com",
                "api.bilibili.com",
                "passport.bilibili.com",
                "www.bilibili.tv",
                "b23.tv",
            ]
            .iter()
            .any(|allowed| host.eq_ignore_ascii_case(allowed))
    } else if text.starts_with("BV") {
        bili_core::Bvid::new(text).is_ok()
    } else {
        ["av", "ss", "ep"].iter().any(|&prefix| {
            text.strip_prefix(prefix).is_some_and(|digits| {
                digits.bytes().all(|b| b.is_ascii_digit())
                    && digits.parse::<u64>().is_ok_and(|id| id > 0)
            })
        })
    };
    supported.then_some(text)
}

fn toggle(selected: &mut HashSet<PartRef>, part: &PartRef) {
    if !selected.remove(part) {
        selected.insert(part.clone());
    }
}

fn rate_value(value: &str) -> Option<f64> {
    // The accepted numeric range is the same in each selected unit, before conversion.
    value
        .trim()
        .parse()
        .ok()
        .filter(|rate| (0.0..=MAX_RATE_VALUE).contains(rate))
}

fn effective_download_threads(input: &str, default: u16) -> Option<u16> {
    let input = input.trim();
    if input.is_empty() {
        Some(default)
    } else {
        parse_download_threads(input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bili_core::{Aid, Cid, MediaItem, RepresentationKey};

    #[test]
    fn clipboard_download_input_preserves_part_and_rejects_unrelated_text() {
        let part = "https://www.bilibili.com/video/BV1xx411c7mD?p=2";
        for input in [
            part,
            "HTTPS://B23.TV/abcd",
            "https://m.bilibili.com/bangumi/play/ep123",
            "BV1xx411c7mD",
            "av123",
            "ss456",
            "ep789",
        ] {
            assert_eq!(
                clipboard_download_input(&format!(" {input}\n")),
                Some(input)
            );
        }
        for input in [
            "",
            "shared video https://b23.tv/abcd",
            "http://b23.tv/abcd",
            "https://b23.tv.evil.test/abcd",
            "https://b23.tv@evil.test/abcd",
            "https://evil.test/?host=b23.tv",
            "https://www.bilibili.com:444/video/av123",
            "https://www.bilibili.com\\@evil.test/video/av123",
            "BV1xx411c7!",
            "av0",
            "ep+1",
            "ss18446744073709551616",
        ] {
            assert_eq!(clipboard_download_input(input), None, "{input}");
        }
    }

    #[test]
    fn rate_units_convert_to_optional_bytes_per_second() {
        use RateUnit::*;
        for (value, unit, expected) in [
            (1.0, KiBPerSec, Some(1_024)),
            (1.0, MiBPerSec, Some(1_048_576)),
            (1.0, GiBPerSec, Some(1_073_741_824)),
            (1.0, Kbps, Some(125_000)),
            (1.0, Mbps, Some(125_000_000)),
            (0.5, KiBPerSec, Some(512)),
            (0.000_001, KiBPerSec, Some(1)),
            (f64::MAX, Mbps, Some(u64::MAX)),
            (0.0, MiBPerSec, None),
            (-1.0, MiBPerSec, None),
            (f64::NAN, MiBPerSec, None),
            (f64::INFINITY, MiBPerSec, None),
        ] {
            assert_eq!(
                rate_bytes_per_sec(value, unit),
                expected,
                "{value} {unit:?}"
            );
        }
    }

    #[test]
    fn dialog_rate_preserves_the_saved_mib_limit() {
        assert_eq!(
            default_dialog_rate(1.5, "KiBPerSec"),
            (1_536.0, RateUnit::KiBPerSec)
        );
        assert_eq!(
            default_dialog_rate(100.0, "KiBPerSec"),
            (100.0, RateUnit::MiBPerSec)
        );
        assert_eq!(
            default_dialog_rate(1.5, "unknown"),
            (1.5, RateUnit::MiBPerSec)
        );
    }

    #[test]
    fn a_shared_directory_only_has_a_category_for_uniform_batches() {
        use SearchCategory::{All, Bangumi, Video};
        assert_eq!(common_category([Bangumi, Bangumi]), Some(Bangumi));
        assert_eq!(common_category([Bangumi, Video]), None);
        assert_eq!(common_category([All]), None);
    }

    fn two_part_config() -> (Config, Vec<PartRef>) {
        let aid = Aid::new(1).unwrap();
        let reference = ContentRef::Video(aid);
        let parts: Vec<_> = (1..=2)
            .map(|n| Part {
                reference: PartRef {
                    content: reference.clone(),
                    aid,
                    cid: Cid::new(n).unwrap(),
                    episode: None,
                },
                ordinal: n as u32,
                title: n.to_string(),
                duration_ms: None,
                preview: false,
            })
            .collect();
        let selected: Vec<_> = parts.iter().map(|p| p.reference.clone()).collect();
        let catalogs = selected
            .iter()
            .enumerate()
            .map(|(index, part)| {
                let representations = [64, 80]
                    .into_iter()
                    .take(2 - index)
                    .map(|quality| RepresentationKey {
                        part: part.clone(),
                        id: u64::from(quality),
                        quality,
                        codec: "avc1".to_owned(),
                        width: None,
                        height: None,
                        fps: None,
                        dynamic_range: None,
                        color: None,
                        bandwidth: 100,
                        audio: false,
                        sample_rate: None,
                        channels: None,
                        language: None,
                    })
                    .collect();
                (
                    part.clone(),
                    Ok(QualityCatalog {
                        part: part.clone(),
                        advertised: vec![],
                        representations,
                        revision: 1,
                        preview: false,
                    }),
                )
            })
            .collect();
        let prepared = PreparedItem {
            item: MediaItem {
                reference,
                bvid: None,
                title: "测试内容".to_owned(),
                cover: None,
                duration_ms: None,
                parts,
                source: None,
                description: None,
                author: None,
            },
            category: SearchCategory::Video,
            selected: selected.clone(),
            catalogs,
        };
        let mut config = Config::new(
            Config::intent(std::slice::from_ref(&prepared)),
            String::new(),
            0.0,
            RateUnit::MiBPerSec,
        );
        config.accept(vec![prepared], None, HashSet::new());
        (config, selected)
    }

    #[test]
    fn partial_admission_leaves_unadmitted_parts_selected_for_retry() {
        let (mut config, parts) = two_part_config();
        let id = JobId::new();
        config.record_admission(id, &parts[0]);
        config.record_admission(id, &parts[0]);

        assert_eq!(config.receipts.len(), 1);
        assert!(config.admitted.contains(&parts[0]));
        let retry = config.requests(None, 0., "", 4).unwrap();
        assert_eq!(retry.len(), 1);
        assert_eq!(retry[0].selection.part, parts[1]);
    }

    #[test]
    fn selected_parts_capture_the_current_default_or_explicit_thread_count() {
        let (config, _) = two_part_config();
        let requests = |input, default| config.requests(None, 0., input, default);
        for (input, default, expected) in
            [("", 4, 4), (" ", 12, 12), ("1", 12, 1), ("128", 12, 128)]
        {
            let selected = requests(input, default).unwrap();
            assert_eq!(selected.len(), 2);
            for request in selected {
                assert_eq!(request.context.download_threads, Some(expected));
            }
        }
        for invalid in ["0", "129", "2.5"] {
            assert!(requests(invalid, 4).is_none());
        }
    }

    #[test]
    fn a_strict_quality_must_work_for_every_selected_part() {
        let (mut config, selected) = two_part_config();
        assert_eq!(config.rows[0].quality, Some(64));
        config.rows[0].quality = Some(80);
        assert!(!config.valid_rows());
        config.rows[0].selected.remove(&selected[1]);
        assert!(config.valid_rows());
        let requests = config.requests(None, 0., "", 4).unwrap();
        assert_eq!(requests[0].selection.quality, Some(80));
    }
}
