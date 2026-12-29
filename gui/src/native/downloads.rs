//! Downloads queue grouped by source project; all mutations go through the bridge.
use super::{
    widgets::{action_button, button, Palette, CAPTION_HEIGHT},
    App, Page,
};
use crate::{
    backend::{self, Command, Operation, Outcome},
    icons::glyph,
    prefs::BackgroundScope,
};
use bili_core::{
    ContentRef, CoreError, ErrorCode, JobAction, JobId, JobPhase, JobSnapshot, OutputInfo, PartRef,
    QueueSnapshot, RemoveMode, SearchCategory, SourceProject, StreamTopology,
};
use gpui::{
    div, img, prelude::*, px, relative, rgba, AnyElement, ClickEvent, ClipboardItem, Corner, Div,
    Entity, FocusHandle, FontWeight, KeyDownEvent, ObjectFit, RenderImage, Rgba, ScrollHandle,
    SharedString, Stateful, Task, Window,
};
use gpui_component::{
    button::{Button, ButtonVariant},
    checkbox::Checkbox,
    dialog::DialogButtonProps,
    input::Input,
    popover::Popover,
    radio::Radio,
    Disableable, WindowExt,
};
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Filter {
    Active,
    Failed,
    Completed,
    #[default]
    All,
}
impl Filter {
    fn of(job: &JobSnapshot) -> Filter {
        if job.phase.is_active() {
            Self::Active
        } else if matches!(job.phase, JobPhase::Failed | JobPhase::NeedsAttention)
            || (job.phase == JobPhase::Completed && job.error.is_some())
            || job
                .components
                .iter()
                .any(|component| component.error.is_some())
        {
            Self::Failed
        } else if job.phase == JobPhase::Completed {
            Self::Completed
        } else {
            Self::All
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum ProjectKey {
    Source(ContentRef),
    Legacy(JobId),
}

impl ProjectKey {
    fn of(job: &JobSnapshot) -> Self {
        project_meta(job).map_or(Self::Legacy(job.id), |meta| {
            Self::Source(meta.reference.clone())
        })
    }

    fn label(&self) -> String {
        match self {
            Self::Source(ContentRef::Video(id)) => format!("av{id}"),
            Self::Source(ContentRef::Bangumi(id)) => format!("ss{id}"),
            Self::Source(ContentRef::Episode(id)) => format!("ep{id}"),
            Self::Legacy(id) => format!("legacy-{id}"),
        }
    }
}

struct Group<'a> {
    key: String,
    title: String,
    jobs: Vec<&'a JobSnapshot>,
}

impl Group<'_> {
    fn is_flat(&self) -> bool {
        self.jobs.len() == 1
    }
}

#[derive(Debug, PartialEq)]
struct TransferProgress {
    bytes_done: u64,
    bytes_total: Option<u64>,
    percent: Option<u8>,
}

struct Sample((Instant, u64));

const SPEED_WINDOW: Duration = Duration::from_secs(2);
const SAMPLE_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Clone)]
enum DeleteTarget {
    Job(JobId),
    Jobs(Vec<JobId>),
}

impl DeleteTarget {
    fn matches(&self, job: &JobSnapshot) -> bool {
        match self {
            Self::Job(id) => job.id == *id,
            Self::Jobs(ids) => ids.contains(&job.id),
        }
    }
}

enum AccountAvatar {
    Loading,
    Ready(Arc<RenderImage>),
    Failed,
}

impl QueueView {
    pub(super) fn avatar_loaded(
        &mut self,
        result: Result<bili_core::CoverBytes, bili_core::CoreError>,
    ) {
        let Some((_, _, state @ AccountAvatar::Loading)) = &mut self.avatar else {
            return;
        };
        *state = result
            .ok()
            .and_then(|bytes| image::load_from_memory(&bytes.bytes).ok())
            .map_or(AccountAvatar::Failed, |image| {
                let mut image = image.into_rgba8();
                for pixel in image.pixels_mut() {
                    pixel.0.swap(0, 2);
                }
                AccountAvatar::Ready(Arc::new(RenderImage::new([image::Frame::new(image)])))
            });
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DetailTab {
    Overview,
    Files,
    Source,
}

enum QueueMedia {
    Loading(JobId),
    Returned(bili_core::Result<OutputInfo>),
}

impl QueueMedia {
    fn finish(&mut self, id: JobId, result: bili_core::Result<OutputInfo>) {
        if matches!(self, Self::Loading(job) if *job == id) {
            *self = Self::Returned(result);
        }
    }
}

struct QueueDetail {
    job: JobId,
    focus: FocusHandle,
    previous_focus: FocusHandle,
    tab: DetailTab,
    scroll: ScrollHandle,
    location_error: Option<String>,
    media: Option<QueueMedia>,
}

#[derive(Default)]
pub(super) struct QueueView {
    filter: Filter,
    kind: Option<SearchCategory>,
    oldest_first: bool,
    account_open: bool,
    account_menu_focus: Option<FocusHandle>,
    avatar: Option<(u64, String, AccountAvatar)>,
    checked: HashSet<JobId>,
    samples: HashMap<JobId, Vec<Sample>>,
    speed_refresh: Option<Task<()>>,
    detail: Option<QueueDetail>,
    error_details: HashSet<JobId>,
    recycle: bool,
    removal: Option<(String, Option<String>)>,
}

impl QueueView {
    pub(super) fn reveal_admission(&mut self) {
        // The first GUI snapshot may already be terminal, so Active alone
        // would hide fast completions and failures.
        self.filter = Filter::All;
        self.kind = None;
    }
}

fn project_meta(job: &JobSnapshot) -> Option<&SourceProject> {
    job.plan.as_ref()?.context.as_ref()?.project.as_ref()
}

fn job_title(job: &JobSnapshot) -> String {
    job.plan
        .as_ref()
        .map(|p| p.title.clone())
        .or_else(|| {
            job.output
                .as_ref()?
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| format!("任务 {}", job.id))
}

fn group_key(job: &JobSnapshot) -> String {
    ProjectKey::of(job).label()
}

fn group_jobs(
    jobs: &[Arc<JobSnapshot>],
    filter: Filter,
    kind: Option<SearchCategory>,
    oldest_first: bool,
) -> Vec<Group<'_>> {
    let mut groups = Vec::new();
    let mut positions = HashMap::new();
    for job in jobs {
        if filter != Filter::All && Filter::of(job) != filter {
            continue;
        }
        let meta = project_meta(job);
        let category = meta.and_then(|meta| meta.category);
        if kind.is_some() && kind != category {
            continue;
        }
        let position = *positions.entry(ProjectKey::of(job)).or_insert_with(|| {
            let position = groups.len();
            groups.push(Group {
                key: group_key(job),
                title: meta.map_or_else(|| job_title(job), |meta| meta.title.clone()),
                jobs: Vec::new(),
            });
            position
        });
        groups[position].jobs.push(job);
    }
    for group in &mut groups {
        if oldest_first {
            group
                .jobs
                .sort_by_key(|job| (job.created_at.is_none(), job.created_at));
        } else {
            group.jobs.sort_by_key(|job| Reverse(job.created_at));
        }
    }
    groups
}

fn job_error(job: &JobSnapshot) -> Option<&bili_core::CoreError> {
    job.error.as_ref().or_else(|| {
        job.components
            .iter()
            .find_map(|component| component.error.as_ref())
    })
}

fn job_state(job: &JobSnapshot) -> (u8, &'static str) {
    use JobPhase::*;
    if Filter::of(job) == Filter::Failed {
        return (
            0,
            match job_error(job).map(|error| error.code) {
                Some(ErrorCode::VerificationRequired) => "需验证",
                Some(ErrorCode::Remux) => "封装失败",
                _ if job.phase == Completed => "附件失败",
                _ => "失败",
            },
        );
    }
    let (rank, short) = match job.phase {
        Downloading => (1, "下载中"),
        Resolving | Remuxing | Verifying | Committing | Pausing | Cancelling => {
            (3, phase_name(job.phase))
        }
        Downloaded => (4, phase_name(job.phase)),
        Queued => (5, phase_name(job.phase)),
        Paused => (6, "已暂停"),
        Cancelled => (7, "已停止"),
        Completed => (8, "已完成"),
        Failed | NeedsAttention => unreachable!("failed jobs handled above"),
    };
    (rank, short)
}

fn group_state(group: &Group<'_>) -> (u8, &'static str) {
    group
        .jobs
        .iter()
        .map(|job| job_state(job))
        .min_by_key(|(rank, _)| *rank)
        .expect("queue groups are nonempty")
}

const KINDS: [(Option<SearchCategory>, &str, &str); 4] = [
    (None, "queue-kind-all", "所有类型"),
    (Some(SearchCategory::Bangumi), "queue-kind-bangumi", "番剧"),
    (Some(SearchCategory::Film), "queue-kind-film", "影视"),
    (Some(SearchCategory::Video), "queue-kind-video", "视频"),
];

const FILTERS: [(Filter, &str, &str); 4] = [
    (Filter::All, "queue-all", "全部"),
    (Filter::Active, "queue-active", "进行中"),
    (Filter::Completed, "queue-completed", "已完成"),
    (Filter::Failed, "queue-failed", "失败"),
];

fn hairline(p: Palette) -> Rgba {
    Rgba {
        a: 0.22,
        ..p.border
    }
}

fn transfer_row(
    title: String,
    progress: TransferProgress,
    state: (u8, &'static str),
    selection: (Checkbox, bool),
    chevron: Option<bool>,
    nested: bool,
    p: Palette,
) -> Stateful<Div> {
    let (checkbox, selected) = selection;
    let complete = progress.percent == Some(100);
    let status_color = if state.0 == 0 { p.danger } else { p.muted };
    let fill = if complete { p.success } else { p.accent };
    div()
        .id("transfer-row")
        .flex()
        .flex_col()
        .flex_shrink_0()
        .min_w_0()
        .border_t_1()
        .border_color(hairline(p))
        .when(selected, |row| row.bg(p.tint))
        .focusable()
        .tab_stop(true)
        .cursor_pointer()
        .hover(move |row| row.bg(p.tint))
        .focus(move |row| row.border_color(p.accent))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .pl(if nested { px(32.) } else { px(12.) })
                .pr_3()
                .py_2()
                .child(checkbox)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .when_some(chevron, |line, expanded| {
                                    line.child(
                                        glyph(
                                            if expanded {
                                                "icons/chevron-down.svg"
                                            } else {
                                                "icons/chevron-right.svg"
                                            },
                                            p.muted,
                                        )
                                        .flex_shrink_0(),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_sm()
                                        .line_clamp(1)
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(title),
                                )
                                .when_some(progress.percent, |line, percent| {
                                    line.child(
                                        note(format!("{percent}%"), p)
                                            .flex_shrink_0()
                                            .text_color(fill),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_end()
                                .gap_1()
                                .child(
                                    note(state.1, p)
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .text_color(status_color),
                                )
                                .child(note("·", p).flex_shrink_0())
                                .child(
                                    note(size_label(progress.bytes_done, progress.bytes_total), p)
                                        .flex_shrink_0()
                                        .whitespace_nowrap(),
                                ),
                        ),
                ),
        )
        .child(div().w_full().h(px(4.)).bg(hairline(p)).when_some(
            progress.percent,
            |track, percent| {
                track.child(
                    div()
                        .w(relative(f32::from(percent) / 100.))
                        .h_full()
                        .bg(fill),
                )
            },
        ))
}

fn compact_button(
    id: &'static str,
    label: &'static str,
    p: Palette,
    enabled: bool,
) -> Stateful<Div> {
    action_button(id, label, p, false, enabled)
        .min_h(px(26.))
        .px_2()
        .rounded_sm()
        .flex_shrink_0()
        .bg(Rgba { a: 0., ..p.surface })
        .border_color(Rgba { a: 0., ..p.border })
}

fn compact_icon_button(
    id: &'static str,
    icon: &'static str,
    label: &'static str,
    p: Palette,
    enabled: bool,
) -> Stateful<Div> {
    compact_button(id, "", p, enabled)
        .gap_1()
        .child(glyph(icon, if enabled { p.text } else { p.muted }).flex_shrink_0())
        .when(!label.is_empty(), |button| button.child(label))
}

fn filter_item(
    id: &'static str,
    icon: Option<&'static str>,
    label: &'static str,
    count: Option<usize>,
    selected: bool,
    p: Palette,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_between()
        .h(px(29.))
        .px_2()
        .border_l_1()
        .border_color(Rgba { a: 0., ..p.accent })
        .text_sm()
        .text_color(if selected { p.text } else { p.muted })
        .when(selected, |item| item.bg(p.tint).border_color(p.accent))
        .focusable()
        .tab_stop(true)
        .cursor_pointer()
        .hover(move |s| s.bg(p.tint))
        .focus(move |s| s.border_color(p.accent))
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .when_some(icon, |item, path| {
                    item.child(glyph(path, if selected { p.accent } else { p.muted }))
                })
                .child(label),
        )
        .child(
            div()
                .text_color(if selected { p.accent } else { p.muted })
                .child(count.map_or_else(|| "—".into(), |count| count.to_string())),
        )
}

fn size_label(done: u64, total: Option<u64>) -> String {
    let total = total.filter(|&total| total > 0);
    format!(
        "{} / {}",
        bytes(done),
        total.map_or_else(|| "—".into(), bytes)
    )
}

fn speed_label(rate: Option<f64>) -> String {
    rate.map_or_else(|| "—".into(), |rate| format!("{}/s", bytes(rate as u64)))
}

fn queue_percent(done: u128, total: Option<u64>, completed: bool) -> Option<u8> {
    if completed {
        return Some(100);
    }
    let total = u128::from(total.filter(|&total| total > 0)?);
    // Bytes can be fully transferred while remux, verification or commit
    // is still pending (or has failed). Only completion fills the track.
    (done <= total).then(|| (done * 100 / total).min(99) as u8)
}

fn job_percent(job: &JobSnapshot) -> Option<u8> {
    queue_percent(
        u128::from(job.downloaded),
        job.total,
        Filter::of(job) == Filter::Completed,
    )
}

fn group_progress(group: &Group<'_>) -> TransferProgress {
    let mut complete = true;
    let mut bytes_done = 0_u128;
    let mut bytes_total = Some(0_u64);
    for job in &group.jobs {
        complete &= Filter::of(job) == Filter::Completed;
        bytes_done += u128::from(job.downloaded);
        bytes_total = bytes_total
            .zip(job.total.filter(|&total| total > 0))
            .and_then(|(sum, total)| sum.checked_add(total));
    }
    TransferProgress {
        percent: queue_percent(bytes_done, bytes_total, complete),
        bytes_done: u64::try_from(bytes_done).unwrap_or(u64::MAX),
        bytes_total,
    }
}

fn speed(samples: &[(Instant, u64)]) -> Option<f64> {
    let &(end, downloaded) = samples.last()?;
    let &(start, previous) = samples
        .iter()
        .find(|(time, _)| end.duration_since(*time) <= SPEED_WINDOW)?;
    let elapsed = end.duration_since(start);
    if elapsed.is_zero() {
        return None;
    }
    Some(downloaded.checked_sub(previous)? as f64 / elapsed.as_secs_f64())
}

fn effective_checked(checked: &HashSet<JobId>, snapshot: &QueueSnapshot) -> Vec<JobId> {
    if checked.is_empty() {
        return Vec::new();
    }
    let mut positions = HashMap::new();
    let mut jobs = Vec::new();
    for job in &snapshot.jobs {
        let next = positions.len();
        let position = *positions.entry(ProjectKey::of(job)).or_insert(next);
        if checked.contains(&job.id) {
            jobs.push((position, job));
        }
    }
    jobs.sort_by_key(|&(position, job)| (position, job.created_at.is_none(), job.created_at));
    jobs.into_iter().map(|(_, job)| job.id).collect()
}

fn phase_name(phase: JobPhase) -> &'static str {
    match phase {
        JobPhase::Queued => "排队中",
        JobPhase::Resolving => "正在解析",
        JobPhase::Downloading => "正在下载",
        JobPhase::Downloaded => "等待封装",
        JobPhase::Remuxing => "正在封装",
        JobPhase::Verifying => "正在校验",
        JobPhase::Committing => "正在保存",
        JobPhase::Completed => "已完成",
        JobPhase::Pausing => "正在保存断点",
        JobPhase::Paused => "已暂停，可继续",
        JobPhase::Cancelling => "正在取消",
        JobPhase::Cancelled => "已停止，可继续",
        JobPhase::Failed | JobPhase::NeedsAttention => "失败",
    }
}

fn bytes(value: u64) -> String {
    let mut n = value as f64;
    for unit in ["KiB", "MiB", "GiB", "TiB"] {
        if n < 1024.0 {
            break;
        }
        n /= 1024.0;
        if n < 1024.0 || unit == "TiB" {
            return format!("{n:.1} {unit}");
        }
    }
    format!("{value} B")
}

fn row() -> Div {
    div().flex().items_center().flex_wrap().gap_2()
}

fn card(p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap_2()
        .rounded_md()
        .bg(p.surface)
        .p_4()
}

fn note(text: impl Into<SharedString>, p: Palette) -> Div {
    div().text_sm().text_color(p.muted).child(text.into())
}

fn action(
    id: &'static str,
    label: impl Into<SharedString>,
    p: Palette,
    enabled: bool,
    listener: (&Window, &Entity<App>),
    run: impl Fn(&mut App, &mut Window, &mut Context<App>) + 'static,
) -> Stateful<Div> {
    action_button(id, label, p, false, enabled).when(enabled, |view| {
        view.on_click(
            listener
                .0
                .listener_for(listener.1, move |this, _, window, cx| {
                    run(this, window, cx);
                }),
        )
    })
}

fn detail_body(p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .gap_2()
        .text_color(p.text)
        .whitespace_normal()
}

fn detail_fields(p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .border_t_1()
        .border_color(Rgba { a: 0.22, ..p.muted })
}

fn detail_field(label: impl Into<SharedString>, value: impl IntoElement, p: Palette) -> Div {
    div()
        .flex()
        .border_b_1()
        .border_color(Rgba { a: 0.22, ..p.muted })
        .text_sm()
        .text_color(p.text)
        .child(
            div()
                .w(px(104.))
                .flex_shrink_0()
                .px_3()
                .py_2()
                .font_weight(FontWeight::SEMIBOLD)
                .bg(Rgba {
                    a: 0.16,
                    ..p.accent
                })
                .child(label.into()),
        )
        .child(div().flex_1().min_w_0().px_3().py_2().child(value))
}

fn detail_file(
    key: impl std::fmt::Display,
    label: &str,
    path: &Path,
    recorded: bool,
    p: Palette,
    can_use: bool,
    listener: (&Window, &Entity<App>),
) -> Stateful<Div> {
    let value = path.to_string_lossy();
    // Add soft breaks to the display, not the clipboard value.
    let mut display = String::with_capacity(value.len());
    let mut run = 0;
    for ch in value.chars() {
        display.push(ch);
        run += 1;
        if matches!(ch, '/' | '\\') || run == 20 {
            display.push('\u{200b}');
            run = 0;
        }
    }
    let mut controls = row();
    if let std::borrow::Cow::Borrowed(exact) = value {
        let exact = exact.to_owned();
        controls = controls.child(action(
            "copy-path",
            "复制完整路径",
            p,
            true,
            listener,
            move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(exact.clone()));
            },
        ));
    } else {
        controls = controls.child(note("路径包含无法复制为文本的字符", p));
    }
    if recorded {
        let path = path.to_path_buf();
        controls = controls.child(action(
            "reveal-path",
            "打开文件所在位置",
            p,
            can_use,
            listener,
            move |app, _, cx| {
                if let Some(detail) = &mut app.queue.detail {
                    detail.location_error = None;
                }
                app.request(
                    Operation::Reveal {
                        path: path.clone(),
                        select: true,
                    },
                    cx,
                );
            },
        ));
    }
    detail_body(p)
        .id(SharedString::from(format!("detail-file-{key}")))
        .child(detail_fields(p).child(detail_field(label.to_owned(), display, p)))
        .child(controls)
}

fn content_identity(content: &ContentRef) -> String {
    match content {
        ContentRef::Video(id) => format!("av{id}"),
        ContentRef::Bangumi(id) => format!("ss{id}"),
        ContentRef::Episode(id) => format!("ep{id}"),
    }
}

fn public_part_link(part: &PartRef) -> String {
    const PREFIX: &str = "https://www.bilibili.com";
    if let Some(episode) = part.episode {
        return format!("{PREFIX}/bangumi/play/ep{episode}");
    }
    match &part.content {
        // CID isn't a page index. Link to the video, not a guessed part.
        ContentRef::Video(id) => format!("{PREFIX}/video/av{id}"),
        ContentRef::Bangumi(id) => format!("{PREFIX}/bangumi/play/ss{id}"),
        ContentRef::Episode(id) => format!("{PREFIX}/bangumi/play/ep{id}"),
    }
}

fn queue_source(job: &JobSnapshot, p: Palette, listener: (&Window, &Entity<App>)) -> Div {
    let body = detail_body(p);
    let Some(plan) = job.plan.as_ref() else {
        return body.child(note("没有记录网络来源（本地任务或旧记录）", p));
    };
    let part = &plan.part;
    let link = public_part_link(part);
    let source_id = part
        .episode
        .map_or_else(|| content_identity(&part.content), |id| format!("ep{id}"));
    body.child(
        detail_fields(p)
            .when_some(project_meta(job), |view, project| {
                view.child(detail_field("来源项目", project.title.clone(), p))
                    .when(project.ordinal > 0, |view| {
                        view.child(detail_field("项目内序号", project.ordinal.to_string(), p))
                    })
                    .when_some(project.category, |view, category| {
                        let category = match category {
                            SearchCategory::Video => "视频",
                            SearchCategory::Bangumi => "番剧",
                            SearchCategory::Film => "影视",
                            SearchCategory::All => return view,
                        };
                        view.child(detail_field("来源类别", category, p))
                    })
            })
            .child(detail_field("来源 ID", source_id, p))
            .child(detail_field(
                "AID / CID",
                format!("{} / {}", part.aid, part.cid),
                p,
            ))
            .child(detail_field("公开页面", link.clone(), p)),
    )
    .child(row().child(action(
        "copy-source",
        "复制公开链接",
        p,
        true,
        listener,
        move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
        },
    )))
}

fn created_time(unix_ms: u64) -> String {
    // Convert Unix days to Gregorian dates with March-based 400-year cycles.
    let seconds = unix_ms / 1_000;
    let days = seconds / 86_400 + 719_468;
    let era = days / 146_097;
    let day_of_era = days % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = era * 400 + year_of_era + u64::from(month <= 2);
    if year > 9_999 {
        return format!("Unix 毫秒 {unix_ms}（超出日期显示范围）");
    }
    let (hour, minute, second) = (seconds / 3_600 % 24, seconds / 60 % 60, seconds % 60);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

impl App {
    fn queue_operations_available(&self) -> bool {
        self.ready && !self.pending && !self.closing && self.awaiting_snapshot.is_empty()
    }

    pub(super) fn render_downloads(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette();
        let snapshot = self.snapshot.clone();
        let live: HashSet<_> = snapshot.jobs.iter().map(|job| job.id).collect();
        self.queue.checked.retain(|id| live.contains(id));
        self.queue.samples.retain(|id, _| live.contains(id));
        self.sample_downloads(&snapshot, cx);
        let groups = group_jobs(
            &snapshot.jobs,
            self.queue.filter,
            self.queue.kind,
            self.queue.oldest_first,
        );

        let modal_open = self.new_download_open();
        let sidebar = self.queue_filters(&snapshot, p, cx);
        let table = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(self.queue_batch_actions(p, cx))
            .child(
                div()
                    .id("queue-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(groups.is_empty(), |view| {
                        view.child(
                            note(
                                if self.ready && !self.awaiting_snapshot.is_empty() {
                                    "正在同步新任务…"
                                } else if self.ready {
                                    "没有符合条件的任务。"
                                } else {
                                    "下载服务尚未就绪。"
                                },
                                p,
                            )
                            .p_3(),
                        )
                    })
                    .children(
                        groups
                            .into_iter()
                            .map(|group| self.queue_group(group, p, cx)),
                    ),
            );

        let rate = snapshot
            .jobs
            .iter()
            .filter_map(|job| self.queue_speed(job.id))
            .reduce(|a, b| a + b);
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(self.queue_header(p, modal_open, cx))
            .when(!modal_open, |view| {
                view.child(self.discover_status(p, cx).px_2())
            })
            .when_some(self.queue.removal.as_ref(), |view, (summary, error)| {
                view.child(
                    card(p)
                        .child(row().justify_between().child(summary.clone()).child(
                            button("queue-dismiss-report", "关闭", p, false).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.queue.removal = None;
                                    cx.notify();
                                },
                            )),
                        ))
                        .when_some(error.clone(), |view, error| {
                            view.child(div().text_sm().text_color(p.danger).child(error))
                        }),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(sidebar)
                    .child(table),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .h(px(29.))
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(hairline(p))
                    .bg(p.rail)
                    .child(
                        note(
                            if self.output.as_os_str().is_empty() {
                                "保存到：未设置目录".into()
                            } else {
                                format!("保存到：{}", self.output.display())
                            },
                            p,
                        )
                        .flex_1()
                        .min_w_0()
                        .line_clamp(1)
                        .text_ellipsis(),
                    )
                    .child(
                        note(
                            if self.prefs.check_clipboard {
                                "剪贴板识别：开"
                            } else {
                                "剪贴板识别：关"
                            },
                            p,
                        )
                        .flex_shrink_0(),
                    )
                    .child(
                        note(
                            rate.map_or_else(
                                || format!("{} 个任务", snapshot.jobs.len()),
                                |rate| {
                                    format!(
                                        "{} 个任务 · {}",
                                        snapshot.jobs.len(),
                                        speed_label(Some(rate)),
                                    )
                                },
                            ),
                            p,
                        )
                        .flex_shrink_0(),
                    ),
            )
            .into_any_element()
    }

    fn sample_downloads(&mut self, snapshot: &QueueSnapshot, cx: &mut Context<Self>) {
        let now = Instant::now();
        let mut downloading = false;
        for job in &snapshot.jobs {
            if job.phase != JobPhase::Downloading {
                self.queue.samples.remove(&job.id);
                continue;
            }
            downloading = true;
            let samples = self.queue.samples.entry(job.id).or_default();
            samples.retain(|Sample((time, _))| now.duration_since(*time) <= SPEED_WINDOW);
            if samples
                .last()
                .is_some_and(|Sample((_, previous))| job.downloaded < *previous)
            {
                samples.clear();
            }
            if samples
                .last()
                .is_none_or(|Sample((time, _))| now.duration_since(*time) >= SAMPLE_INTERVAL)
            {
                samples.push(Sample((now, job.downloaded)));
            }
        }
        if downloading && self.queue.speed_refresh.is_none() {
            self.queue.speed_refresh = Some(cx.spawn(async move |app, cx| {
                cx.background_executor().timer(SAMPLE_INTERVAL).await;
                let _ = app.update(cx, |app, cx| {
                    app.queue.speed_refresh = None;
                    if app.page == Page::Downloads {
                        cx.notify();
                    }
                });
            }));
        }
    }

    fn queue_filters(
        &self,
        snapshot: &QueueSnapshot,
        p: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let mut states: [HashSet<_>; FILTERS.len()] = std::array::from_fn(|_| HashSet::new());
        let mut kinds: [HashSet<_>; KINDS.len()] = std::array::from_fn(|_| HashSet::new());
        for job in &snapshot.jobs {
            let filter = Filter::of(job);
            let key = ProjectKey::of(job);
            let category = project_meta(job).and_then(|meta| meta.category);
            if self.queue.kind.is_none() || self.queue.kind == category {
                if filter != Filter::All {
                    states[filter as usize].insert(key.clone());
                }
                states[Filter::All as usize].insert(key.clone());
            }
            if self.queue.filter == Filter::All || self.queue.filter == filter {
                if let Some(index) = KINDS
                    .iter()
                    .position(|(kind, _, _)| kind.is_some() && *kind == category)
                {
                    kinds[index].insert(key.clone());
                }
                kinds[0].insert(key);
            }
        }
        div()
            .id("queue-filters")
            .flex()
            .flex_col()
            .flex_shrink_0()
            .w(px(125.))
            .min_h_0()
            .overflow_y_scroll()
            .gap_1()
            .p_2()
            .border_r_1()
            .bg(
                if self.prefs.background_scope == BackgroundScope::WithoutSidebar {
                    p.rail
                } else {
                    Rgba { a: 0.65, ..p.rail }
                },
            )
            .border_color(hairline(p))
            .children(FILTERS.map(|(filter, id, label)| {
                filter_item(
                    id,
                    Some(match filter {
                        Filter::All => "icons/inbox.svg",
                        Filter::Active => "icons/download.svg",
                        Filter::Completed => "icons/check.svg",
                        Filter::Failed => "icons/close.svg",
                    }),
                    label,
                    (!self.initializing).then_some(states[filter as usize].len()),
                    self.queue.filter == filter,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.queue.filter != filter {
                        this.queue.filter = filter;
                        this.navigation = this.navigation.wrapping_add(1);
                        cx.notify();
                    }
                }))
            }))
            .child(
                note("按内容", p)
                    .mt_2()
                    .pt_2()
                    .px_2()
                    .border_t_1()
                    .border_color(hairline(p)),
            )
            .children(
                KINDS
                    .into_iter()
                    .zip(kinds)
                    .map(|((kind, id, label), projects)| {
                        filter_item(
                            id,
                            None,
                            label,
                            (!self.initializing).then_some(projects.len()),
                            self.queue.kind == kind,
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.queue.kind != kind {
                                this.queue.kind = kind;
                                this.navigation = this.navigation.wrapping_add(1);
                                cx.notify();
                            }
                        }))
                    }),
            )
    }

    fn queue_header(&mut self, p: Palette, modal_open: bool, cx: &mut Context<Self>) -> Div {
        let enabled = !modal_open && !self.closing;
        let new = compact_button("queue-new", "", p, enabled)
            .gap_1()
            .h_8()
            .min_h_8()
            .whitespace_nowrap()
            .px_3()
            .font_weight(FontWeight::MEDIUM)
            .border_color(if enabled { p.accent } else { p.border })
            .text_color(if enabled { p.accent } else { p.muted })
            .child(glyph(
                "icons/plus.svg",
                if enabled { p.accent } else { p.muted },
            ))
            .child("新建")
            .on_click(cx.listener(|app, _, window, cx| {
                if !app.new_download_open() && !app.closing {
                    app.show_new_download(window, cx);
                }
            }));
        let link = div().w(px(272.)).min_w_0().when(!modal_open, |view| {
            view.child(
                Input::new(&self.download_link)
                    .prefix(glyph("icons/search.svg", p.muted))
                    .disabled(!self.discover_available()),
            )
        });
        div()
            .flex_shrink_0()
            .bg(p.rail)
            .child(
                div()
                    .flex()
                    .h_12()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .child(link)
                    .child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_2()
                            .child(new)
                            .child(div().size_8().child(self.queue_account(p, enabled, cx))),
                    ),
            )
            .child(div().h(px(1.)).bg(hairline(p)))
    }

    fn queue_account(&mut self, p: Palette, enabled: bool, cx: &mut Context<Self>) -> Popover {
        if !enabled {
            self.queue.account_open = false;
        }
        let logged_in = self.auth.as_ref().is_some_and(|auth| auth.logged_in);
        let account = self
            .auth
            .as_ref()
            .filter(|auth| auth.logged_in)
            .and_then(|auth| auth.account.as_ref());
        let name: SharedString = account
            .map(|account| account.name.trim())
            .filter(|name| !name.is_empty())
            .unwrap_or(if logged_in { "已登录" } else { "访客" })
            .to_owned()
            .into();
        let face = account
            .and_then(|account| Some((account.mid, account.face.as_deref()?)))
            .map(|(mid, url)| (mid, url.to_owned()));
        if self
            .queue
            .avatar
            .as_ref()
            .map(|(mid, url, _)| (*mid, url.clone()))
            != face
        {
            self.queue.avatar = None;
        }
        let can_load = self.queue.avatar.is_none()
            && enabled
            && !self.queue.account_open
            && self.ready
            && !self.closing;
        if let Some((mid, url)) = face.filter(|_| can_load) {
            if self.send(Command::Avatar(url.clone())) {
                self.queue.avatar = Some((mid, url, AccountAvatar::Loading));
            }
        }
        let avatar = match &self.queue.avatar {
            Some((_, _, AccountAvatar::Ready(image))) => Some(image.clone()),
            _ => None,
        };
        let focus = self
            .queue
            .account_menu_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let keyboard_focus = focus.clone();
        let app = cx.entity().downgrade();
        let logout_enabled = self.ready && !self.pending;
        let trigger = Button::new("queue-account-avatar")
            .size_8()
            .p_0()
            .rounded_full()
            .tooltip(format!("账号：{name}"))
            .disabled(!enabled)
            .tab_stop(enabled)
            .child(match avatar {
                Some(image) => img(image)
                    .size(gpui::rems(1.875))
                    .rounded_full()
                    .object_fit(ObjectFit::Cover)
                    .into_any_element(),
                None => glyph("icons/user.svg", p.muted).into_any_element(),
            })
            .on_click(cx.listener(move |app, event: &ClickEvent, window, cx| {
                // Popover itself handles mouse presses.
                if event.is_keyboard() && !app.new_download_open() && !app.closing {
                    app.queue.account_open = !app.queue.account_open;
                    if app.queue.account_open {
                        keyboard_focus.focus(window);
                    }
                    cx.notify();
                }
            }));

        Popover::new("queue-account-menu")
            .anchor(Corner::TopRight)
            .appearance(true)
            .trigger(trigger)
            .track_focus(&focus)
            .open(enabled && self.queue.account_open)
            .on_open_change(cx.listener(|app, open: &bool, _, cx| {
                app.queue.account_open = *open;
                cx.notify();
            }))
            .content(move |_, _, cx| {
                let popover = cx.entity().downgrade();
                type AccountAction = fn(&mut App, &mut Context<App>);
                let options: [(_, _, _, _, AccountAction); 3] = [
                    (
                        "queue-settings",
                        "icons/settings.svg",
                        "设置",
                        true,
                        |app, cx| {
                            app.navigate(Page::Settings, cx);
                        },
                    ),
                    (
                        "queue-account-center",
                        "icons/user.svg",
                        if logged_in {
                            "管理 / 切换账号"
                        } else {
                            "登录 / 管理账号"
                        },
                        true,
                        |app, cx| app.open_account(None, cx),
                    ),
                    (
                        "queue-logout",
                        "icons/log-out.svg",
                        "退出登录",
                        logout_enabled,
                        Self::open_logout,
                    ),
                ];
                div()
                    .w(px(164.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(note(name.clone(), p).px_2().line_clamp(1).text_ellipsis())
                    .children(options.into_iter().filter_map(
                        |(id, icon, label, enabled, action)| {
                            if id == "queue-logout" && !logged_in {
                                return None;
                            }
                            let app = app.clone();
                            let popover = popover.clone();
                            Some(
                                compact_icon_button(id, icon, label, p, enabled)
                                    .justify_start()
                                    .when(id == "queue-settings", |button| {
                                        button.track_focus(&focus)
                                    })
                                    .when(enabled, |button| {
                                        button.on_click(move |_, window, cx| {
                                            let _ = popover
                                                .update(cx, |state, cx| state.dismiss(window, cx));
                                            let _ = app.update(cx, action);
                                        })
                                    }),
                            )
                        },
                    ))
            })
    }

    fn queue_batch_actions(&self, p: Palette, cx: &Context<Self>) -> Div {
        // render_downloads has already pruned stale checks.
        let selected = !self.queue.checked.is_empty();
        let can_control = selected && self.ready && !self.closing;
        let can_delete = selected && self.queue_operations_available();
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .min_h(px(36.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(hairline(p))
            .children(
                [
                    ("queue-start", "icons/play.svg", "开始", JobAction::Resume),
                    ("queue-pause", "icons/pause.svg", "暂停", JobAction::Pause),
                    (
                        "queue-cancel",
                        "icons/square.svg",
                        "取消",
                        JobAction::Cancel,
                    ),
                ]
                .into_iter()
                .map(|(id, icon, label, action)| {
                    compact_icon_button(id, icon, label, p, can_control).when(
                        can_control,
                        |button| {
                            button.on_click(cx.listener(move |app, _, _, cx| {
                                for id in effective_checked(&app.queue.checked, &app.snapshot) {
                                    app.control(id, action, cx);
                                }
                            }))
                        },
                    )
                }),
            )
            .child(
                compact_icon_button("queue-delete", "icons/trash.svg", "删除", p, can_delete).when(
                    can_delete,
                    |button| {
                        button.on_click(cx.listener(|app, _, window, cx| {
                            let ids = effective_checked(&app.queue.checked, &app.snapshot);
                            if !ids.is_empty() && app.queue_operations_available() {
                                app.confirm_queue_delete(
                                    DeleteTarget::Jobs(ids),
                                    "所选任务".into(),
                                    window,
                                    cx,
                                );
                            }
                        }))
                    },
                ),
            )
            .child(
                compact_icon_button(
                    "queue-order",
                    if self.queue.oldest_first {
                        "icons/arrow-up.svg"
                    } else {
                        "icons/arrow-down.svg"
                    },
                    "分集顺序",
                    p,
                    true,
                )
                .ml_auto()
                .whitespace_nowrap()
                .text_color(p.muted)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.queue.oldest_first = !this.queue.oldest_first;
                    cx.notify();
                })),
            )
    }

    fn queue_speed(&self, id: JobId) -> Option<f64> {
        let samples = self.queue.samples.get(&id)?;
        speed(&[samples.first()?.0, samples.last()?.0])
    }

    fn queue_group(&self, group: Group<'_>, p: Palette, cx: &Context<Self>) -> Stateful<Div> {
        if group.is_flat() {
            return self.queue_task_row(group.jobs[0], false, p, cx);
        }

        let expanded = self
            .prefs
            .expanded
            .get(&group.key)
            .copied()
            .unwrap_or(!self.prefs.list_collapsed);
        let progress = group_progress(&group);
        let state = group_state(&group);
        let mut selected = false;
        let mut checked = true;
        let ids: Vec<_> = group
            .jobs
            .iter()
            .map(|job| {
                let member_checked = self.queue.checked.contains(&job.id);
                selected |= member_checked;
                checked &= member_checked;
                job.id
            })
            .collect();
        let checkbox = Checkbox::new("check-group")
            .checked(checked)
            .on_click(cx.listener(move |app, checked: &bool, _, cx| {
                cx.stop_propagation();
                if *checked {
                    app.queue.checked.extend(ids.iter().copied());
                } else {
                    for id in &ids {
                        app.queue.checked.remove(id);
                    }
                }
                cx.notify();
            }));
        let key = SharedString::from(group.key);
        let group_row = transfer_row(
            group.title,
            progress,
            state,
            (checkbox, selected),
            Some(expanded),
            false,
            p,
        )
        .on_click(cx.listener({
            let key = key.to_string();
            move |app, _, _, cx| {
                app.prefs.expanded.insert(key.clone(), !expanded);
                app.persist(cx);
            }
        }));

        div()
            .id(key)
            .flex()
            .flex_col()
            .child(group_row)
            .when(expanded, |view| {
                view.children(
                    group
                        .jobs
                        .into_iter()
                        .map(|job| self.queue_task_row(job, true, p, cx)),
                )
            })
    }

    fn queue_task_row(
        &self,
        job: &JobSnapshot,
        nested: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let id = job.id;
        let checked = self.queue.checked.contains(&id);
        let checkbox = Checkbox::new("check-job")
            .checked(checked)
            .on_click(cx.listener(move |app, checked: &bool, _, cx| {
                cx.stop_propagation();
                if *checked {
                    app.queue.checked.insert(id);
                } else {
                    app.queue.checked.remove(&id);
                }
                cx.notify();
            }));
        let job_row = transfer_row(
            job_title(job),
            TransferProgress {
                bytes_done: job.downloaded,
                bytes_total: job.total,
                percent: job_percent(job),
            },
            job_state(job),
            (checkbox, checked),
            None,
            nested,
            p,
        )
        .on_click(cx.listener(move |app, _, window, cx| {
            app.open_queue_detail(id, window, cx);
        }));
        div()
            .id(SharedString::from(format!("task-{id}")))
            .flex()
            .flex_col()
            .child(job_row)
    }

    fn open_queue_detail(&mut self, id: JobId, window: &mut Window, cx: &mut Context<Self>) {
        if self.queue_detail_open() {
            return;
        }
        let previous_focus = window.focused(cx).unwrap_or_else(|| self.focus.clone());
        let focus = cx.focus_handle();
        self.queue.detail = Some(QueueDetail {
            job: id,
            focus,
            previous_focus,
            tab: DetailTab::Overview,
            scroll: ScrollHandle::new(),
            location_error: None,
            media: None,
        });
        self.focus_queue_detail(window);
        cx.notify();
    }

    pub(super) fn queue_detail_open(&self) -> bool {
        self.queue.detail.is_some()
    }

    pub(super) fn focus_queue_detail(&self, window: &mut Window) {
        if let Some(detail) = &self.queue.detail {
            detail.focus.focus(window);
        }
    }

    pub(super) fn close_queue_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(detail) = self.queue.detail.take() {
            detail.previous_focus.focus(window);
            cx.notify();
        }
    }

    pub(super) fn sync_queue_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .queue
            .detail
            .as_ref()
            .is_some_and(|detail| !self.snapshot.jobs.iter().any(|job| job.id == detail.job))
        {
            self.close_queue_detail(window, cx);
        }
    }

    pub(super) fn report_location_failure(&mut self, path: &Path, error: &bili_core::CoreError) {
        let message = backend::error_message(error);
        if let Some(detail) = self.queue.detail.as_mut().filter(|detail| {
            self.snapshot.jobs.iter().any(|job| {
                job.id == detail.job
                    && (job.output.as_deref() == Some(path)
                        || job
                            .components
                            .iter()
                            .any(|component| component.path.as_deref() == Some(path)))
            })
        }) {
            let name = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy();
            detail.location_error = Some(format!("无法打开「{name}」：{message}"));
        } else {
            self.error = Some(format!("无法打开位置：{}\n{message}", path.display()));
        }
    }

    fn check_queue_media(&mut self, id: JobId, cx: &mut Context<Self>) {
        if !self.queue_operations_available()
            || self.controls.contains(&id)
            || !self
                .queue
                .detail
                .as_ref()
                .is_some_and(|detail| detail.job == id)
            || !self
                .snapshot
                .jobs
                .iter()
                .any(|job| job.id == id && job.output.is_some() && !job.phase.is_active())
        {
            return;
        }
        self.request(Operation::OutputInfo(id), cx);
        if let Some(detail) = &mut self.queue.detail {
            detail.media = Some(if self.pending {
                QueueMedia::Loading(id)
            } else {
                QueueMedia::Returned(Err(CoreError::new(
                    ErrorCode::Unavailable,
                    "downloads bridge stopped",
                )))
            });
        }
    }

    pub(super) fn fail_queue_media(&mut self, error: &CoreError) -> bool {
        let Some(media @ QueueMedia::Loading(_)) = self
            .queue
            .detail
            .as_mut()
            .and_then(|detail| detail.media.as_mut())
        else {
            return false;
        };
        *media = QueueMedia::Returned(Err(error.clone()));
        true
    }

    pub(super) fn render_queue_detail(
        &self,
        wallpaper: Option<&Arc<RenderImage>>,
        p: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement> {
        let detail = self.queue.detail.as_ref()?;
        let job = self.snapshot.jobs.iter().find(|job| job.id == detail.job)?;
        let viewport = window.viewport_size();
        let caption_height = px(CAPTION_HEIGHT);
        let dark = self.prefs.resolved_dark(Some(self.system_dark));
        let failed = Filter::of(job) == Filter::Failed;
        let status = if failed && job.phase == JobPhase::Completed {
            "视频已完成 · 附件失败"
        } else if failed {
            job_state(job).1
        } else {
            phase_name(job.phase)
        };
        let app = cx.entity();
        let scroll = detail.scroll.clone();
        let close = cx.listener(|app, _: &ClickEvent, window, cx| {
            cx.stop_propagation();
            app.close_queue_detail(window, cx);
        });
        Some(
            div()
                .absolute()
                .top(caption_height)
                .bottom_0()
                .left_0()
                .right_0()
                .child(
                    div()
                        .id("queue-detail-scrim")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .bg(rgba(0x00000033))
                        .on_click(close),
                )
                .child(
                    div()
                        .id("queue-detail-panel")
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_0()
                        .w((viewport.width * 0.60).min(px(640.)))
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .occlude()
                        .bg(p.surface)
                        .track_focus(&detail.focus)
                        .on_key_down(cx.listener(|app, event: &KeyDownEvent, window, cx| {
                            if event.keystroke.key == "escape" {
                                cx.stop_propagation();
                                app.close_queue_detail(window, cx);
                            }
                        }))
                        .when_some(wallpaper, |panel, wallpaper| {
                            // Match the queue's wallpaper coordinates, not the panel's width.
                            panel
                                .child(
                                    img(wallpaper.clone())
                                        .absolute()
                                        .top_0()
                                        .right_0()
                                        .w(viewport.width)
                                        .h(viewport.height - caption_height)
                                        .object_fit(ObjectFit::Cover)
                                        .opacity(self.prefs.opacity / 100.),
                                )
                                .child(div().absolute().inset_0().bg(Rgba {
                                    a: if dark { 0.72 } else { 0.78 },
                                    ..p.surface
                                }))
                        })
                        .child(
                            div()
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .px_4()
                                .py_2()
                                .border_b_1()
                                .border_color(Rgba { a: 0.2, ..p.muted })
                                .text_color(p.text)
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .child(
                                            div()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .line_clamp(2)
                                                .text_ellipsis()
                                                .child(job_title(job)),
                                        )
                                        .child(
                                            note(status, p)
                                                .when(failed, |view| view.text_color(p.danger)),
                                        ),
                                )
                                .child(
                                    button("queue-detail-close", "", p, false)
                                        .flex_shrink_0()
                                        .child(glyph("icons/close.svg", p.text))
                                        .on_click(cx.listener(|app, _, window, cx| {
                                            app.close_queue_detail(window, cx);
                                        })),
                                ),
                        )
                        .child(
                            row().flex_shrink_0().px_4().py_2().children(
                                [
                                    (DetailTab::Overview, "detail-overview", "概要"),
                                    (DetailTab::Files, "detail-files", "文件"),
                                    (DetailTab::Source, "detail-source", "来源"),
                                ]
                                .into_iter()
                                .map(|(tab, id, label)| {
                                    button(id, label, p, detail.tab == tab)
                                        .min_h_0()
                                        .h(px(30.))
                                        .on_click(cx.listener(move |app, _, _, cx| {
                                            if let Some(detail) = &mut app.queue.detail {
                                                if detail.tab != tab {
                                                    detail.tab = tab;
                                                    detail.scroll = ScrollHandle::new();
                                                    cx.notify();
                                                }
                                            }
                                        }))
                                }),
                            ),
                        )
                        .child(
                            div()
                                .id("queue-detail-body")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .track_scroll(&detail.scroll)
                                .focusable()
                                .tab_stop(true)
                                .border_1()
                                .border_color(rgba(0x00000000))
                                .focus(move |style| style.border_color(p.accent))
                                .on_key_down(move |event: &KeyDownEvent, window, cx| {
                                    let direction = match event.keystroke.key.as_str() {
                                        "pageup" => 1.,
                                        "pagedown" => -1.,
                                        _ => return,
                                    };
                                    let mut offset = scroll.offset();
                                    offset.y = (offset.y + scroll.bounds().size.height * direction)
                                        .clamp(-scroll.max_offset().height, px(0.));
                                    scroll.set_offset(offset);
                                    window.refresh();
                                    cx.stop_propagation();
                                })
                                .px_4()
                                .pb_4()
                                .child(match detail.tab {
                                    DetailTab::Overview => {
                                        self.queue_overview(job, p, window, &app)
                                    }
                                    DetailTab::Files => {
                                        self.queue_files(detail, job, p, (window, &app))
                                    }
                                    DetailTab::Source => queue_source(job, p, (window, &app)),
                                }),
                        ),
                ),
        )
    }

    fn queue_overview(
        &self,
        job: &JobSnapshot,
        p: Palette,
        window: &Window,
        app: &Entity<Self>,
    ) -> Div {
        let id = job.id;
        let listener = (window, app);
        let can_control = self.ready && !self.closing && !self.controls.contains(&id);
        let can_use = can_control && self.queue_operations_available();
        let filter = Filter::of(job);
        let error = job_error(job);
        let mut controls = row();
        let control = |name, label, job_action| {
            action(name, label, p, can_control, listener, move |this, _, cx| {
                this.control(id, job_action, cx);
            })
        };
        if job.phase.is_active() {
            if !matches!(job.phase, JobPhase::Pausing | JobPhase::Cancelling) {
                controls = controls.child(control("pause", "暂停", JobAction::Pause));
            }
        } else if matches!(job.phase, JobPhase::Paused | JobPhase::Cancelled) {
            controls = controls.child(control("resume", "继续下载", JobAction::Resume));
        } else if filter == Filter::Failed {
            match error.map(|error| error.code) {
                Some(ErrorCode::LoginRequired | ErrorCode::EntitlementRequired) => {
                    if let Some(profile) = self
                        .auth
                        .as_ref()
                        .filter(|auth| auth.logged_in)
                        .and_then(|auth| {
                            auth.profiles
                                .iter()
                                .find(|profile| Some(&profile.id) == auth.selected_profile.as_ref())
                        })
                    {
                        let profile_id = profile.id.clone();
                        controls = controls.child(action(
                            "current-account",
                            format!("使用当前账号重试（{}）", profile.account.name),
                            p,
                            can_use,
                            listener,
                            move |this, _, cx| {
                                this.request(
                                    Operation::RetargetProfile {
                                        id,
                                        profile: Some(profile_id.clone()),
                                    },
                                    cx,
                                );
                            },
                        ));
                    }
                    controls = controls.child(action(
                        "account",
                        "选择账号",
                        p,
                        can_use,
                        listener,
                        move |this, window, cx| {
                            this.close_queue_detail(window, cx);
                            this.open_account_for(id, cx);
                        },
                    ));
                }
                Some(ErrorCode::RepresentationChanged)
                    if error.is_some_and(|error| {
                        error.operation == "selected representation verification"
                    }) =>
                {
                    controls =
                        controls.child(control("repair", "重新校验与封装", JobAction::Retry));
                }
                Some(
                    ErrorCode::Unavailable
                    | ErrorCode::VerificationRequired
                    | ErrorCode::RegionRestricted
                    | ErrorCode::RepresentationChanged,
                ) => {}
                _ => {
                    controls = controls.child(control(
                        "retry",
                        if job.phase == JobPhase::Completed {
                            "重试附件"
                        } else {
                            "重试"
                        },
                        JobAction::Retry,
                    ))
                }
            }
        }
        let delete_title = job_title(job);
        controls = controls.child(action(
            "delete",
            "删除",
            p,
            can_use,
            listener,
            move |this, window, cx| {
                this.confirm_queue_delete(DeleteTarget::Job(id), delete_title.clone(), window, cx);
            },
        ));

        detail_body(p)
            .child(
                detail_fields(p)
                    .child(detail_field("任务 ID", id.to_string(), p))
                    .child(detail_field(
                        "创建时间",
                        job.created_at.map_or_else(|| "未记录".into(), created_time),
                        p,
                    ))
                    .when(job.phase == JobPhase::Completed, |view| {
                        view.child(detail_field("完成时间", "未记录", p))
                    })
                    .child(detail_field(
                        "传输量",
                        size_label(job.downloaded, job.total),
                        p,
                    ))
                    .when_some(
                        self.queue_speed(id).filter(|_| job.phase.is_active()),
                        |view, rate| {
                            view.child(detail_field("下载速度", speed_label(Some(rate)), p))
                        },
                    )
                    .when_some(job.plan.as_deref(), |view, plan| {
                        let video = &plan.video;
                        let dimension =
                            |n: Option<u32>| n.map_or_else(|| "未知".into(), |n| n.to_string());
                        let topology = match plan.topology {
                            StreamTopology::Dash => "DASH",
                            StreamTopology::Direct => "直连单文件",
                            StreamTopology::Sequential => "顺序分段",
                        };
                        view.child(detail_field(
                            "计划视频",
                            format!(
                                "画质 ID {} · 表示 ID {} · {} · {} × {}",
                                video.quality,
                                video.id,
                                video.codec,
                                dimension(video.width),
                                dimension(video.height)
                            ),
                            p,
                        ))
                        .when_some(video.dynamic_range.as_deref(), |view, range| {
                            view.child(detail_field("动态范围", range.to_owned(), p))
                        })
                        .child(detail_field(
                            "计划音频",
                            match &plan.audio {
                                Some(audio) => {
                                    let mut text = format!(
                                        "画质 ID {} · 表示 ID {} · {}",
                                        audio.quality, audio.id, audio.codec
                                    );
                                    if let Some(rate) = audio.sample_rate {
                                        text.push_str(&format!(" · {rate} Hz"));
                                    }
                                    if let Some(channels) = audio.channels {
                                        text.push_str(&format!(" · {channels} 声道"));
                                    }
                                    text
                                }
                                None => "无独立音轨记录".into(),
                            },
                            p,
                        ))
                        .child(detail_field("流结构", topology, p))
                        .when_some(
                            plan.context
                                .as_ref()
                                .and_then(|context| context.download_threads),
                            |view, threads| {
                                view.child(detail_field("下载线程", threads.to_string(), p))
                            },
                        )
                    })
                    .when(job.plan.is_none(), |view| {
                        view.child(detail_field("下载方案", "未记录", p))
                    }),
            )
            .when_some(error, |view, error| {
                view.child(
                    div()
                        .text_sm()
                        .text_color(p.danger)
                        .child(backend::error_message(error)),
                )
                .child(row().child(note(backend::error_code(error), p)).child(
                    button("error-details", "错误信息", p, false).on_click(window.listener_for(
                        app,
                        move |this, _, _, cx| {
                            if !this.queue.error_details.remove(&id) {
                                this.queue.error_details.insert(id);
                            }
                            cx.notify();
                        },
                    )),
                ))
                .when(self.queue.error_details.contains(&id), |view| {
                    view.child(note(error.operation.clone(), p))
                        .when_some(error.native_code, |view, code| {
                            view.child(note(format!("原生错误码 {code}"), p))
                        })
                })
            })
            .child(controls)
    }

    fn queue_files(
        &self,
        detail: &QueueDetail,
        job: &JobSnapshot,
        p: Palette,
        listener: (&Window, &Entity<Self>),
    ) -> Div {
        let can_use = self.queue_operations_available() && !self.controls.contains(&job.id);
        let id = job.id;
        let mut files = detail_body(p)
            .when_some(detail.location_error.as_ref(), |view, message| {
                view.child(note(message.clone(), p).text_color(p.danger))
            });
        if let Some(path) = &job.output {
            files = files.child(detail_file(
                "main",
                "输出文件",
                path,
                true,
                p,
                can_use,
                listener,
            ));
            files = files
                .child(
                    row()
                        .child(action(
                            "media-info",
                            if detail.media.is_some() {
                                "收起媒体信息"
                            } else {
                                "媒体信息"
                            },
                            p,
                            detail.media.is_some() || (can_use && !job.phase.is_active()),
                            listener,
                            move |this, _, cx| {
                                if let Some(detail) =
                                    this.queue.detail.as_mut().filter(|d| d.job == id)
                                {
                                    if detail.media.take().is_some() {
                                        cx.notify();
                                    } else {
                                        this.check_queue_media(id, cx);
                                    }
                                }
                            },
                        ))
                        .when(
                            matches!(&detail.media, Some(QueueMedia::Returned(_))),
                            |view| {
                                view.child(action(
                                    "check-media-again",
                                    "重新检查",
                                    p,
                                    can_use && !job.phase.is_active(),
                                    listener,
                                    move |this, _, cx| this.check_queue_media(id, cx),
                                ))
                            },
                        ),
                )
                .when_some(detail.media.as_ref(), |view, media| {
                    view.child(render_media_info(media, p))
                });
        } else if let Some(plan) = job
            .plan
            .as_ref()
            .filter(|_| job.phase != JobPhase::Completed)
        {
            files = files.child(note("尚无输出记录", p)).child(detail_file(
                "planned",
                "计划保存位置",
                &plan.destination,
                false,
                p,
                can_use,
                listener,
            ));
        } else {
            files = files.child(note("没有已保存的输出文件记录", p));
        }
        files.children(job.components.iter().enumerate().map(|(index, component)| {
            if let Some(error) = &component.error {
                detail_fields(p)
                    .child(detail_field(
                        component.name.clone(),
                        note(backend::error_message(error), p).text_color(p.danger),
                        p,
                    ))
                    .into_any_element()
            } else if let Some(path) = &component.path {
                detail_file(index, &component.name, path, true, p, can_use, listener)
                    .into_any_element()
            } else {
                detail_fields(p)
                    .child(detail_field(component.name.clone(), "没有文件记录", p))
                    .into_any_element()
            }
        }))
    }

    fn deletion_selection<'a>(
        &'a self,
        target: &'a DeleteTarget,
    ) -> impl Iterator<Item = &'a JobSnapshot> {
        self.snapshot
            .jobs
            .iter()
            .map(AsRef::as_ref)
            .filter(|job| target.matches(job))
    }

    fn removal_blocked(&self, job: &JobSnapshot) -> bool {
        job.phase.is_active() || self.controls.contains(&job.id)
    }

    fn confirm_queue_delete(
        &mut self,
        target: DeleteTarget,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_queue_detail(window, cx);
        self.queue.recycle = false;
        let app = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            let Some(app) = app.upgrade() else {
                return dialog;
            };
            let state = app.read(cx);
            let p = state.palette();
            let (count, blocked) = state
                .deletion_selection(&target)
                .fold((0, false), |(count, blocked), job| {
                    (count + 1, blocked || state.removal_blocked(job))
                });
            let can_confirm = count > 0 && !blocked && state.queue_operations_available();
            let recycle = cfg!(windows) && state.queue.recycle;
            let body = div()
                .flex()
                .flex_col()
                .gap_3()
                .child(title.clone())
                .child(note(format!("共 {count} 条记录。"), p))
                .child(
                    row().children(
                        [
                            (false, "records-only", "仅移除记录，保留文件"),
                            (true, "recycle-files", "同时回收任务文件"),
                        ]
                        .into_iter()
                        .map(|(value, id, text)| {
                            let app = app.downgrade();
                            Radio::new(id)
                                .label(text)
                                .checked(recycle == value)
                                .disabled(value && !cfg!(windows))
                                .on_click(move |_, _, cx| {
                                    let _ = app.update(cx, |state, cx| {
                                        state.queue.recycle = value;
                                        cx.notify();
                                    });
                                })
                        }),
                    ),
                )
                .when(recycle, |view| {
                    view.child(note(
                        "只回收通过校验且属于任务的文件。可在系统回收站恢复文件。",
                        p,
                    ))
                })
                .when(!cfg!(windows), |view| {
                    view.child(note("当前平台无法使用回收站，可以仅移除记录。", p))
                })
                .when(blocked, |view| {
                    view.child(
                        div()
                            .text_color(p.danger)
                            .child("请先暂停此范围内的下载，并等待操作完成。"),
                    )
                })
                .when(count == 0, |view| view.child(note("没有可删除的记录。", p)));
            let app = app.downgrade();
            let target = target.clone();
            dialog
                .width((window.viewport_size().width - px(64.)).min(px(520.)))
                .title("删除下载记录")
                .close_button(false)
                .overlay_closable(false)
                .button_props(
                    DialogButtonProps::default()
                        .cancel_text("取消")
                        .ok_text("确认删除")
                        .ok_variant(ButtonVariant::Danger),
                )
                .footer(move |ok, cancel, window, cx| {
                    let cancel = cancel(window, cx);
                    let confirm = if can_confirm {
                        ok(window, cx)
                    } else {
                        Button::new("confirm-remove-disabled")
                            .label("确认删除")
                            .disabled(true)
                            .into_any_element()
                    };
                    vec![cancel, confirm]
                })
                .on_ok(move |_, _, cx| {
                    app.update(cx, |state, cx| {
                        if !state.queue_operations_available() {
                            return false;
                        }
                        let mut ids = Vec::new();
                        for job in state.deletion_selection(&target) {
                            if state.removal_blocked(job) {
                                return false;
                            }
                            ids.push(job.id);
                        }
                        if ids.is_empty() {
                            return false;
                        }
                        let mode = if cfg!(windows) && state.queue.recycle {
                            RemoveMode::RecycleFiles
                        } else {
                            RemoveMode::RecordsOnly
                        };
                        state.request(Operation::Remove { ids, mode }, cx);
                        true
                    })
                    .unwrap_or(false)
                })
                .child(body)
        });
    }

    pub(super) fn queue_outcome(
        &mut self,
        outcome: Outcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Outcome> {
        match outcome {
            Outcome::OutputInfo { id, result } => {
                if let Some(media) = self
                    .queue
                    .detail
                    .as_mut()
                    .filter(|detail| detail.job == id)
                    .and_then(|detail| detail.media.as_mut())
                {
                    media.finish(id, result);
                }
            }
            Outcome::Removed(report) => {
                let summary = format!(
                    "已移除 {} 条记录，回收 {} 个文件。",
                    report.removed.len(),
                    report.recycled.len()
                );
                let error = report.errors.first().map(|error| {
                    let text = format!(
                        "{}（{}）",
                        backend::error_message(error),
                        backend::error_code(error)
                    );
                    if report.errors.len() > 1 {
                        format!("{text} · 共 {} 项错误", report.errors.len())
                    } else {
                        text
                    }
                });
                for id in report.removed {
                    if self
                        .queue
                        .detail
                        .as_ref()
                        .is_some_and(|detail| detail.job == id)
                    {
                        self.close_queue_detail(window, cx);
                    }
                    self.queue.error_details.remove(&id);
                    self.queue.checked.remove(&id);
                    self.queue.samples.remove(&id);
                }
                self.queue.removal = Some((summary, error));
            }
            Outcome::Retargeted(id) => {
                self.notice = Some("已更换此任务的凭据，其他任务保持原账号。");
                self.control(id, JobAction::Retry, cx);
            }
            Outcome::Revealed => {}
            other => return Some(other),
        }
        cx.notify();
        None
    }
}

fn output_integrity(info: &OutputInfo) -> &'static str {
    if info.media.is_some() {
        "通过：重新计算的 SHA-256 和文件大小均与记录一致。"
    } else {
        "没有可检查的输出文件，无法校验文件完整性。"
    }
}

fn render_media_info(state: &QueueMedia, p: Palette) -> Div {
    let checking = |value| detail_fields(p).child(detail_field("检查结果", value, p));
    let info = match state {
        QueueMedia::Loading(_) => return checking(note("正在检查文件完整性和媒体信息…", p)),
        QueueMedia::Returned(Err(error)) => {
            let message = match (error.code, error.operation.as_str()) {
                (_, "downloads bridge stopped") => "下载后台已停止，请重新启动应用。".into(),
                (ErrorCode::Conflict, "completed output ownership or content changed") => {
                    "文件完整性校验失败：文件已修改，或与这条下载记录不匹配。".into()
                }
                _ => format!("无法检查媒体信息：{}", backend::error_message(error)),
            };
            return checking(note(message, p).text_color(p.danger));
        }
        QueueMedia::Returned(Ok(info)) => info,
    };
    let Some(media) = &info.media else {
        let message = if info.output.is_some() {
            "输出文件不存在，无法校验文件完整性。"
        } else {
            output_integrity(info)
        };
        return checking(note(message, p).text_color(p.danger));
    };
    detail_fields(p)
        .child(detail_field("完整性校验", output_integrity(info), p))
        .child(detail_field(
            "容器",
            media.format.clone().unwrap_or_else(|| "未知".into()),
            p,
        ))
        .when_some(
            media.duration_us.filter(|duration| *duration >= 0),
            |view, duration| {
                view.child(detail_field(
                    "时长",
                    format!("{:.3} 秒", duration as f64 / 1_000_000.),
                    p,
                ))
            },
        )
        .children(media.streams.iter().map(|stream| {
            let kind = match stream.media_type.as_str() {
                "Video" => "视频",
                "Audio" => "音频",
                "Subtitle" => "字幕",
                kind => kind,
            };
            let mut value = stream.codec.clone();
            if let Some((width, height)) = stream.width.zip(stream.height) {
                value.push_str(&format!(" · {width} × {height}"));
            }
            if let Some((num, den)) = stream.frame_rate_num.zip(stream.frame_rate_den) {
                if num > 0 && den > 0 {
                    value.push_str(&format!(" · {:.3} fps", f64::from(num) / f64::from(den)));
                }
            }
            if let Some(rate) = stream.sample_rate {
                value.push_str(&format!(" · {rate} Hz"));
            }
            if let Some(channels) = stream.channels {
                value.push_str(&format!(" · {channels} 声道"));
            }
            detail_field(format!("{kind} #{}", stream.index), value, p)
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bili_core::{
        Aid, Cid, DownloadContext, EpisodeId, MergePolicy, RepresentationKey, SeasonId, StreamPlan,
    };

    #[test]
    fn video_source_does_not_guess_a_part_index_from_cid() {
        let part = PartRef {
            content: ContentRef::Video(Aid::new(42).unwrap()),
            aid: Aid::new(42).unwrap(),
            cid: Cid::new(123_456).unwrap(),
            episode: None,
        };
        assert_eq!(
            public_part_link(&part),
            "https://www.bilibili.com/video/av42"
        );
    }

    #[test]
    fn creation_time_uses_the_calendar_and_preserves_out_of_range_values() {
        assert_eq!(created_time(1_709_164_800_000), "2024-02-29 00:00:00 UTC");
        assert_eq!(
            created_time(u64::MAX),
            "Unix 毫秒 18446744073709551615（超出日期显示范围）"
        );
    }

    fn test_job(
        id: u32,
        created_at: Option<u64>,
        phase: JobPhase,
        source: Option<(ContentRef, SearchCategory)>,
    ) -> JobSnapshot {
        let plan = source.map(|(reference, category)| {
            let part = PartRef {
                content: reference.clone(),
                aid: Aid::new(1).unwrap(),
                cid: Cid::new(1).unwrap(),
                episode: None,
            };
            Arc::new(StreamPlan {
                schema_version: 1,
                fingerprint: String::new(),
                part: part.clone(),
                title: format!("episode-{id}"),
                video: RepresentationKey {
                    part,
                    id: 1,
                    quality: 1,
                    codec: "avc".into(),
                    width: None,
                    height: None,
                    fps: None,
                    dynamic_range: None,
                    color: None,
                    bandwidth: 0,
                    audio: false,
                    sample_rate: None,
                    channels: None,
                    language: None,
                },
                audio: None,
                topology: StreamTopology::Dash,
                segments: Vec::new(),
                destination: "output.mp4".into(),
                merge: MergePolicy::Automatic,
                sidecars: Default::default(),
                keep_temp: false,
                catalog_revision: 1,
                context: Some(DownloadContext {
                    project: Some(SourceProject {
                        reference,
                        title: format!("project-{id}"),
                        category: Some(category),
                        cover: None,
                        ordinal: id,
                    }),
                    download_threads: Some(4),
                    ..Default::default()
                }),
            })
        });
        JobSnapshot {
            id: format!("00000000-0000-0000-0000-{id:012}").parse().unwrap(),
            revision: 1,
            plan,
            phase,
            downloaded: 0,
            total: None,
            output: None,
            skipped: false,
            error: None,
            components: Vec::new(),
            created_at,
        }
    }

    #[test]
    fn persisted_keys_distinguish_source_kinds_and_legacy_jobs() {
        let legacy = test_job(1, None, JobPhase::Queued, None);
        assert_eq!(group_key(&legacy), format!("legacy-{}", legacy.id));
        for (reference, key) in [
            (ContentRef::Video(Aid::new(1).unwrap()), "av1"),
            (ContentRef::Bangumi(SeasonId::new(1).unwrap()), "ss1"),
            (ContentRef::Episode(EpisodeId::new(1).unwrap()), "ep1"),
        ] {
            let job = test_job(
                1,
                None,
                JobPhase::Queued,
                Some((reference, SearchCategory::Video)),
            );
            assert_eq!(group_key(&job), key);
        }
    }

    #[test]
    fn grouping_filters_then_sorts_jobs_without_reordering_groups() {
        let video = Some((
            ContentRef::Video(Aid::new(1).unwrap()),
            SearchCategory::Video,
        ));
        let series = Some((
            ContentRef::Bangumi(SeasonId::new(1).unwrap()),
            SearchCategory::Bangumi,
        ));
        let jobs = [
            test_job(1, Some(30), JobPhase::Downloading, video.clone()),
            test_job(2, Some(100), JobPhase::Queued, series),
            test_job(3, Some(10), JobPhase::Queued, video.clone()),
            test_job(4, None, JobPhase::Queued, None),
            test_job(5, Some(5), JobPhase::Failed, video.clone()),
            test_job(6, None, JobPhase::Queued, video),
        ]
        .map(Arc::new);
        for (oldest_first, order) in [(false, [0, 2, 5]), (true, [2, 0, 5])] {
            let groups = group_jobs(&jobs, Filter::Active, None, oldest_first);
            assert_eq!(
                groups
                    .iter()
                    .map(|group| group.key.as_str())
                    .collect::<Vec<_>>(),
                ["av1", "ss1", &group_key(&jobs[3])]
            );
            assert_eq!(groups[0].title, "project-1");
            assert_eq!(groups[2].title, job_title(&jobs[3]));
            assert_eq!(
                groups[0].jobs.iter().map(|job| job.id).collect::<Vec<_>>(),
                order.map(|index| jobs[index].id)
            );
        }
        let groups = group_jobs(&jobs, Filter::Failed, Some(SearchCategory::Video), false);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].jobs[0].id, jobs[4].id);
        assert!(group_jobs(&jobs, Filter::Failed, Some(SearchCategory::Bangumi), false).is_empty());
    }

    #[test]
    fn only_projects_with_multiple_jobs_are_collapsible() {
        let video = |aid| {
            Some((
                ContentRef::Video(Aid::new(aid).unwrap()),
                SearchCategory::Video,
            ))
        };
        let jobs = [
            test_job(1, None, JobPhase::Queued, video(1)),
            test_job(2, None, JobPhase::Queued, video(1)),
            test_job(3, None, JobPhase::Queued, video(2)),
            test_job(4, None, JobPhase::Queued, None),
        ]
        .map(Arc::new);
        let groups = group_jobs(&jobs, Filter::All, None, false);
        assert_eq!(
            groups
                .iter()
                .map(|group| (group.jobs.len(), group.is_flat()))
                .collect::<Vec<_>>(),
            [(2, false), (1, true), (1, true)]
        );
    }

    #[test]
    fn admission_reveals_live_and_fast_finished_jobs_from_failed_and_other_type_filters() {
        let project = Some((
            ContentRef::Video(Aid::new(1).unwrap()),
            SearchCategory::Video,
        ));
        for phase in [JobPhase::Queued, JobPhase::Completed, JobPhase::Failed] {
            let jobs = [Arc::new(test_job(1, None, phase, project.clone()))];
            let mut queue = QueueView {
                filter: Filter::Failed,
                kind: Some(SearchCategory::Bangumi),
                ..Default::default()
            };
            assert!(group_jobs(&jobs, queue.filter, queue.kind, queue.oldest_first).is_empty());

            queue.reveal_admission();

            let visible = group_jobs(&jobs, queue.filter, queue.kind, queue.oldest_first);
            assert_eq!(visible[0].jobs[0].id, jobs[0].id);
        }
    }

    #[test]
    fn active_filter_includes_live_phases_not_paused_or_stopped_jobs() {
        let jobs = [
            test_job(1, None, JobPhase::Queued, None),
            test_job(2, None, JobPhase::Resolving, None),
            test_job(3, None, JobPhase::Remuxing, None),
            test_job(4, None, JobPhase::Paused, None),
            test_job(5, None, JobPhase::Cancelled, None),
        ]
        .map(Arc::new);
        let active = group_jobs(&jobs, Filter::Active, None, false);
        assert_eq!(
            active
                .iter()
                .map(|group| group.jobs[0].id)
                .collect::<Vec<_>>(),
            [jobs[0].id, jobs[1].id, jobs[2].id]
        );
    }

    #[test]
    fn all_shows_completed_and_failed_projects_with_their_actual_state() {
        let jobs = [
            test_job(
                1,
                Some(10),
                JobPhase::Completed,
                Some((
                    ContentRef::Video(Aid::new(1).unwrap()),
                    SearchCategory::Video,
                )),
            ),
            test_job(2, Some(20), JobPhase::Completed, None),
            test_job(
                3,
                Some(30),
                JobPhase::Failed,
                Some((
                    ContentRef::Video(Aid::new(1).unwrap()),
                    SearchCategory::Video,
                )),
            ),
        ]
        .map(Arc::new);

        let completed = group_jobs(&jobs, Filter::Completed, None, false);
        assert_eq!(completed.len(), 2);
        assert!(completed
            .iter()
            .all(|group| group_state(group).1 == "已完成"
                && group_progress(group).percent == Some(100)));
        let mixed = group_jobs(&jobs, Filter::default(), None, false);
        assert_eq!(mixed.len(), 2);
        assert_eq!(group_state(&mixed[0]).1, "失败");
        assert_ne!(group_progress(&mixed[0]).percent, Some(100));
        assert_eq!(group_state(&mixed[1]).1, "已完成");
    }

    #[test]
    fn group_progress_requires_positive_totals_and_an_in_range_sum() {
        let mut done = test_job(1, None, JobPhase::Completed, None);
        done.downloaded = 100;
        done.total = Some(100);
        for (downloaded, total, bytes_total, percent) in [
            (50, Some(100), Some(200), Some(75)),
            (50, None, None, None),
            (0, Some(0), None, None),
            (100, Some(100), Some(200), Some(99)),
            (101, Some(100), Some(200), None),
        ] {
            let mut active = test_job(2, None, JobPhase::Downloading, None);
            active.downloaded = downloaded;
            active.total = total;
            let group = Group {
                key: "av1".into(),
                title: "project".into(),
                jobs: vec![&done, &active],
            };
            assert_eq!(
                group_progress(&group),
                TransferProgress {
                    bytes_done: 100 + downloaded,
                    bytes_total,
                    percent,
                }
            );
        }
    }

    #[test]
    fn speed_uses_only_recent_distinct_timestamps() {
        let start = Instant::now();
        let end = start + Duration::from_secs(3);
        let boundary = end - SPEED_WINDOW;
        for (samples, expected) in [
            (&[][..], None),
            (&[(end, 600)][..], None),
            (&[(end, 400), (end, 600)][..], None),
            (&[(start, 100), (end, 600)][..], None),
            (&[(start, 100), (boundary, 400), (end, 600)][..], Some(100.)),
            (&[(boundary, 600), (end, 600)][..], Some(0.)),
            (&[(boundary, 600), (end, 400)][..], None),
        ] {
            assert_eq!(speed(samples), expected);
        }
    }

    #[test]
    fn checked_jobs_keep_group_order_then_admission_order_across_filters() {
        let video = Some((
            ContentRef::Video(Aid::new(1).unwrap()),
            SearchCategory::Video,
        ));
        let jobs = [
            test_job(1, Some(5), JobPhase::Completed, video.clone()),
            test_job(2, Some(1), JobPhase::Queued, None),
            test_job(3, Some(20), JobPhase::Downloading, video.clone()),
            test_job(4, Some(10), JobPhase::Failed, video.clone()),
            test_job(5, None, JobPhase::Paused, video),
        ]
        .map(Arc::new);
        let selected = [jobs[1].id, jobs[2].id, jobs[3].id, jobs[4].id];
        let removed = test_job(6, Some(0), JobPhase::Cancelled, None).id;
        let checked = selected.into_iter().chain([removed]).collect();
        let snapshot = QueueSnapshot {
            jobs: jobs.into(),
            ..Default::default()
        };
        let effective = effective_checked(&checked, &snapshot);
        assert_eq!(
            effective,
            [selected[2], selected[1], selected[3], selected[0]]
        );
        let target = DeleteTarget::Jobs(effective);
        assert!(!target.matches(&snapshot.jobs[0]));
        assert!(snapshot.jobs[1..].iter().all(|job| target.matches(job)));
    }

    #[test]
    fn progress_with_no_positive_total_shows_bytes_and_no_fill() {
        let mut job = test_job(1, None, JobPhase::Downloading, None);
        for total in [None, Some(0)] {
            job.total = total;
            assert_eq!(job_percent(&job), None);
            assert_eq!(size_label(job.downloaded, job.total), "0 B / —");
        }
        job.downloaded = 1536;
        assert_eq!(size_label(job.downloaded, job.total), "1.5 KiB / —");
    }

    #[test]
    fn progress_shows_transfer_percentage_and_actual_byte_resets() {
        let mut job = test_job(1, None, JobPhase::Downloading, None);
        job.total = Some(2048);
        for (downloaded, expected) in [
            (2048, (Some(99), "2.0 KiB / 2.0 KiB")),
            (1024, (Some(50), "1.0 KiB / 2.0 KiB")),
            (2047, (Some(99), "2.0 KiB / 2.0 KiB")),
            (3072, (None, "3.0 KiB / 2.0 KiB")),
        ] {
            job.downloaded = downloaded;
            assert_eq!(job_percent(&job), expected.0);
            assert_eq!(size_label(job.downloaded, job.total), expected.1);
        }
    }

    #[test]
    fn failed_remux_keeps_bytes_without_presenting_task_or_group_as_complete() {
        let mut job = test_job(1, None, JobPhase::Failed, None);
        job.downloaded = 2048;
        job.total = Some(2048);
        job.error = Some(bili_core::CoreError::new(
            ErrorCode::Remux,
            "packet-copy remux",
        ));
        let jobs = [Arc::new(job)];
        let groups = group_jobs(&jobs, Filter::Failed, None, false);
        let group = &groups[0];
        let progress = group_progress(group);
        assert_eq!((progress.bytes_done, progress.percent), (2048, Some(99)));
        assert_eq!(group_state(group).1, "封装失败");
        assert_eq!(job_percent(&jobs[0]), Some(99));
        assert_eq!(
            size_label(jobs[0].downloaded, jobs[0].total),
            "2.0 KiB / 2.0 KiB"
        );
    }

    #[test]
    fn attachment_failure_keeps_a_finished_media_group_below_completion() {
        let completed_job = |id| {
            let mut job = test_job(
                id,
                None,
                JobPhase::Completed,
                Some((
                    ContentRef::Video(Aid::new(1).unwrap()),
                    SearchCategory::Video,
                )),
            );
            job.downloaded = 2048;
            job.total = Some(2048);
            job
        };
        let first = Arc::new(completed_job(1));
        let mut second = completed_job(2);
        let jobs = [first.clone(), Arc::new(second.clone())];
        let groups = group_jobs(&jobs, Filter::All, None, false);
        assert!(!groups[0].is_flat());
        assert_eq!(group_state(&groups[0]).1, "已完成");
        assert_eq!(group_progress(&groups[0]).percent, Some(100));

        second.components.push(bili_core::ComponentResult {
            name: "字幕".into(),
            path: None,
            error: Some(bili_core::CoreError::new(
                ErrorCode::Unavailable,
                "subtitle",
            )),
            omissions: 0,
        });
        let jobs = [first, Arc::new(second)];
        let groups = group_jobs(&jobs, Filter::All, None, false);
        assert_eq!(job_state(&jobs[1]).1, "附件失败");
        assert_eq!(job_percent(&jobs[1]), Some(99));
        assert_eq!(group_state(&groups[0]).1, "附件失败");
        assert_eq!(group_progress(&groups[0]).percent, Some(99));
    }

    #[test]
    fn media_result_only_replaces_the_matching_in_flight_check() {
        let id = "00000000-0000-0000-0000-000000000001".parse().unwrap();
        let other = "00000000-0000-0000-0000-000000000002".parse().unwrap();
        let error = || {
            CoreError::new(
                ErrorCode::Conflict,
                "completed output ownership or content changed",
            )
        };
        let output = || OutputInfo {
            job: id,
            output: None,
            media: None,
            components: Vec::new(),
        };
        let mut state = QueueMedia::Loading(id);
        state.finish(other, Err(error()));
        assert!(matches!(&state, QueueMedia::Loading(job) if *job == id));
        state.finish(id, Ok(output()));
        state.finish(id, Err(error()));
        assert!(matches!(state, QueueMedia::Returned(Ok(info)) if info.job == id));
    }

    #[test]
    fn media_info_reports_rehash_instead_of_trusting_the_recorded_path() {
        let mut info = OutputInfo {
            job: "00000000-0000-0000-0000-000000000000".parse().unwrap(),
            output: Some("output.mp4".into()),
            media: None,
            components: Vec::new(),
        };
        assert_eq!(
            output_integrity(&info),
            "没有可检查的输出文件，无法校验文件完整性。"
        );
        info.media = Some(bili_core::remux::MediaProbe {
            format: Some("mp4".into()),
            duration_us: None,
            streams: Vec::new(),
        });
        assert_eq!(
            output_integrity(&info),
            "通过：重新计算的 SHA-256 和文件大小均与记录一致。"
        );
    }
}
