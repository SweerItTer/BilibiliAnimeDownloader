//! Downloads queue grouped by source project; all mutations go through the bridge.
use super::{
    widgets::{action_button, button, heading, Palette},
    App, Page,
};
use crate::backend::{self, Operation, Outcome};
use bili_core::{
    ContentRef, ErrorCode, JobAction, JobId, JobPhase, JobSnapshot, OutputInfo, QueueSnapshot,
    RemoveMode, SearchCategory, SourceProject,
};
use gpui::{
    div, prelude::*, px, relative, AnyElement, ClickEvent, Div, FontFeatures, FontWeight,
    SharedString, Stateful, Task, TextAlign, Window,
};
use gpui_component::{
    button::{Button, ButtonVariant},
    checkbox::Checkbox,
    dialog::DialogButtonProps,
    radio::Radio,
    Disableable, WindowExt,
};
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Filter {
    #[default]
    Active,
    Failed,
    Completed,
}
impl Filter {
    fn of(job: &JobSnapshot) -> Filter {
        if matches!(job.phase, JobPhase::Failed | JobPhase::NeedsAttention)
            || job
                .components
                .iter()
                .any(|component| component.error.is_some())
        {
            Self::Failed
        } else if job.phase == JobPhase::Completed {
            Self::Completed
        } else {
            Self::Active
        }
    }
}

/// `(进行中, 失败, 已完成)` task counts for the Discover home summary.
pub(super) fn queue_counts(snapshot: &QueueSnapshot) -> [usize; 3] {
    let mut counts = [0; 3];
    for job in &snapshot.jobs {
        counts[Filter::of(job) as usize] += 1;
    }
    counts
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
    kind: Option<SearchCategory>,
    jobs: Vec<&'a JobSnapshot>,
}

#[derive(Debug, PartialEq)]
struct GroupProgress {
    done_eps: usize,
    total_eps: usize,
    bytes_done: u64,
    bytes_total: Option<u64>,
    fill: Option<f32>,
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

#[derive(Default)]
pub(super) struct QueueView {
    filter: Filter,
    kind: Option<SearchCategory>,
    oldest_first: bool,
    checked: HashSet<JobId>,
    samples: HashMap<JobId, Vec<Sample>>,
    speed_refresh: Option<Task<()>>,
    error_details: HashSet<JobId>,
    recycle: bool,
    removal: Option<(String, Option<String>)>,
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
        if Filter::of(job) != filter {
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
                kind: category,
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

fn group_progress(group: &Group<'_>) -> GroupProgress {
    let mut done_eps = 0;
    let mut bytes_done = 0_u128;
    let mut bytes_total = Some(0_u64);
    let mut positive_totals = true;
    for job in &group.jobs {
        done_eps += usize::from(job.phase == JobPhase::Completed);
        bytes_done += u128::from(job.downloaded);
        bytes_total = bytes_total
            .zip(job.total)
            .and_then(|(sum, total)| sum.checked_add(total));
        positive_totals &= job.total.is_some_and(|total| total > 0);
    }
    let fill = bytes_total
        .filter(|&total| positive_totals && total > 0 && bytes_done <= u128::from(total))
        .map(|total| (bytes_done as f64 / total as f64) as f32);
    GroupProgress {
        done_eps,
        total_eps: group.jobs.len(),
        bytes_done: u64::try_from(bytes_done).unwrap_or(u64::MAX),
        bytes_total,
        fill,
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

fn transfer_progress(downloaded: u64, total: Option<u64>) -> (Option<f32>, String) {
    let done = bytes(downloaded);
    let Some(total) = total.filter(|&total| total > 0 && downloaded <= total) else {
        return (None, format!("已下载 {done} · 总大小未知"));
    };
    let ratio = (downloaded as f64 / total as f64) as f32;
    let percent = u128::from(downloaded) * 100 / u128::from(total);
    (
        Some(ratio),
        format!("已下载 {done} / {} · {percent}%", bytes(total)),
    )
}

fn progress_track(fill: Option<f32>, p: Palette) -> Div {
    div()
        .w_full()
        .h(px(12.))
        .rounded_full()
        .overflow_hidden()
        .border_1()
        .border_color(p.border)
        .bg(p.canvas)
        .when_some(fill, |track, ratio| {
            track.child(div().w(relative(ratio)).h_full().bg(p.accent))
        })
}

fn numeric_column(width: f32, text: String, p: Palette) -> Div {
    static TABULAR: LazyLock<FontFeatures> =
        LazyLock::new(|| FontFeatures(Arc::new(vec![("tnum".into(), 1)])));
    let mut column = note(text, p)
        .w(px(width))
        .flex_shrink_0()
        .text_ellipsis()
        .text_align(TextAlign::Right);
    column
        .text_style()
        .get_or_insert_with(Default::default)
        .font_features = Some(TABULAR.clone());
    column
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
    cx: &Context<App>,
    run: impl Fn(&mut App, &mut Window, &mut Context<App>) + 'static,
) -> Stateful<Div> {
    action_button(id, label, p, false, enabled).when(enabled, |view| {
        view.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| run(this, window, cx)))
    })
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
        let counts = queue_counts(&snapshot);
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

        let tabs = row().children(
            [
                (Filter::Active, "queue-active", "进行中"),
                (Filter::Failed, "queue-failed", "失败"),
                (Filter::Completed, "queue-completed", "已完成"),
            ]
            .into_iter()
            .map(|(filter, id, label)| {
                button(
                    id,
                    format!("{label} {}", counts[filter as usize]),
                    p,
                    self.queue.filter == filter,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.queue.filter = filter;
                    cx.notify();
                }))
            }),
        );
        let filters = row()
            .children(
                [
                    (None, "queue-kind-all", "全部类型"),
                    (Some(SearchCategory::Video), "queue-kind-video", "视频"),
                    (Some(SearchCategory::Bangumi), "queue-kind-bangumi", "番剧"),
                    (Some(SearchCategory::Film), "queue-kind-film", "影视"),
                ]
                .into_iter()
                .map(|(kind, id, label)| {
                    button(id, label, p, self.queue.kind == kind).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.queue.kind = kind;
                            cx.notify();
                        },
                    ))
                }),
            )
            .child(
                button(
                    "queue-order",
                    if self.queue.oldest_first {
                        "最早添加在前"
                    } else {
                        "最新添加在前"
                    },
                    p,
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.queue.oldest_first = !this.queue.oldest_first;
                    cx.notify();
                })),
            );

        let toolbar = self.queue_toolbar(cx);
        let mut content = div().flex().flex_col().gap_2().min_w(px(608.));
        if groups.is_empty() {
            content = content.child(note(
                if self.ready {
                    "没有符合条件的任务。"
                } else {
                    "下载服务尚未就绪。"
                },
                p,
            ));
        } else {
            content = content.children(
                groups
                    .into_iter()
                    .map(|group| self.queue_group(group, p, cx)),
            );
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(heading("下载", p))
            .child(tabs)
            .child(filters)
            .child(toolbar)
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
                    .id("queue-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .overflow_x_scroll()
                    .child(content),
            )
            .child(
                div()
                    .h(px(28.))
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .child(
                        note(
                            if self.output.as_os_str().is_empty() {
                                "未设置目录".into()
                            } else {
                                self.output.display().to_string()
                            },
                            p,
                        )
                        .line_clamp(1)
                        .text_ellipsis(),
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

    fn queue_toolbar(&self, cx: &Context<Self>) -> Div {
        let selected = !effective_checked(&self.queue.checked, &self.snapshot).is_empty();
        row()
            .children(
                [
                    ("queue-start", "开始", JobAction::Resume),
                    ("queue-pause", "暂停", JobAction::Pause),
                    ("queue-cancel", "取消", JobAction::Cancel),
                ]
                .into_iter()
                .map(|(id, label, action)| {
                    Button::new(id)
                        .label(label)
                        .disabled(!selected || !self.ready || self.closing)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            for id in effective_checked(&app.queue.checked, &app.snapshot) {
                                app.control(id, action, cx);
                            }
                        }))
                }),
            )
            .child(
                Button::new("queue-delete")
                    .label("删除")
                    .disabled(!selected || !self.queue_operations_available())
                    .on_click(cx.listener(|app, _, window, cx| {
                        let ids = effective_checked(&app.queue.checked, &app.snapshot);
                        if !ids.is_empty() && app.queue_operations_available() {
                            app.confirm_queue_delete(
                                DeleteTarget::Jobs(ids),
                                "所选任务".into(),
                                window,
                                cx,
                            );
                        }
                    })),
            )
    }

    fn queue_group(&self, group: Group<'_>, p: Palette, cx: &Context<Self>) -> Stateful<Div> {
        let expanded = self
            .prefs
            .expanded
            .get(&group.key)
            .copied()
            .unwrap_or(!self.prefs.list_collapsed);
        let progress = group_progress(&group);
        let throughput = group
            .jobs
            .iter()
            .filter_map(|job| {
                let samples = self.queue.samples.get(&job.id)?;
                speed(&[samples.first()?.0, samples.last()?.0])
            })
            .reduce(|sum, speed| sum + speed);
        let (state, state_color) = if group
            .jobs
            .iter()
            .any(|job| job.phase == JobPhase::Downloading)
        {
            ("下载中", p.accent)
        } else if self.queue.filter == Filter::Failed {
            ("失败", p.danger)
        } else if progress.done_eps == progress.total_eps {
            ("已完成", p.muted)
        } else {
            ("排队中", p.muted)
        };
        let ids: Vec<_> = group.jobs.iter().map(|job| job.id).collect();
        let checked = ids.iter().all(|id| self.queue.checked.contains(id));
        let header = div()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .min_h(px(48.))
            .bg(p.surface)
            .rounded_md()
            .child(
                Checkbox::new("check-group")
                    .checked(checked)
                    .on_click(cx.listener(move |app, checked: &bool, _, cx| {
                        if *checked {
                            app.queue.checked.extend(ids.iter().copied());
                        } else {
                            for id in &ids {
                                app.queue.checked.remove(id);
                            }
                        }
                        cx.notify();
                    })),
            )
            .child(
                button("expand", if expanded { "˅" } else { "›" }, p, false)
                    .px_0()
                    .w(px(24.))
                    .min_h(px(24.))
                    .flex_shrink_0()
                    .on_click(cx.listener({
                        let key = group.key.clone();
                        move |app, _, _, cx| {
                            app.prefs.expanded.insert(key.clone(), !expanded);
                            app.persist(cx);
                        }
                    })),
            )
            .when_some(group.kind, |header, kind| {
                header.child(
                    div()
                        .text_size(px(10.))
                        .text_color(p.muted)
                        .flex_shrink_0()
                        .child(match kind {
                            SearchCategory::Video => "视频",
                            SearchCategory::Bangumi => "番剧",
                            SearchCategory::Film => "影视",
                            SearchCategory::All => "全部",
                        }),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_ellipsis()
                    .font_weight(FontWeight::MEDIUM)
                    .child(group.title),
            )
            .child(numeric_column(
                56.,
                format!("{} / {}", progress.done_eps, progress.total_eps),
                p,
            ))
            .child(numeric_column(
                144.,
                format!(
                    "{} / {}",
                    bytes(progress.bytes_done),
                    progress.bytes_total.map_or_else(|| "—".into(), bytes)
                ),
                p,
            ))
            .child(numeric_column(
                80.,
                throughput.map_or_else(|| "—".into(), |rate| format!("{}/s", bytes(rate as u64))),
                p,
            ))
            .child(progress_track(progress.fill, p).w(px(64.)).flex_shrink_0())
            .child(
                note(state, p)
                    .text_color(state_color)
                    .w(px(48.))
                    .flex_shrink_0(),
            );
        div()
            .id(SharedString::from(group.key))
            .flex()
            .flex_col()
            .gap_2()
            .child(header)
            .when(expanded, |view| {
                view.children(
                    group
                        .jobs
                        .into_iter()
                        .map(|job| self.queue_job(job, progress.total_eps > 1, p, cx)),
                )
            })
    }

    fn queue_job(
        &self,
        job: &JobSnapshot,
        show_transfer: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let id = job.id;
        let can_control = self.ready && !self.closing && !self.controls.contains(&id);
        let can_use = can_control && self.queue_operations_available();
        let filter = Filter::of(job);
        let error = job.error.as_ref().or_else(|| {
            job.components
                .iter()
                .find_map(|component| component.error.as_ref())
        });
        let title = job_title(job);
        let mut controls = row();
        let control = |name, label, job_action| {
            action(name, label, p, can_control, cx, move |this, _, cx| {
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
                            cx,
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
                        cx,
                        move |this, _, cx| this.open_account_for(id, cx),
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
        if let Some(path) = &job.output {
            let path = path.clone();
            controls = controls
                .child(action(
                    "reveal",
                    "打开文件所在位置",
                    p,
                    can_use,
                    cx,
                    move |this, _, cx| {
                        this.request(
                            Operation::Reveal {
                                path: path.clone(),
                                select: true,
                            },
                            cx,
                        );
                    },
                ))
                .child(action(
                    "media-info",
                    "媒体信息",
                    p,
                    can_use && !job.phase.is_active(),
                    cx,
                    move |this, _, cx| {
                        this.request(Operation::OutputInfo(id), cx);
                    },
                ));
        }
        let delete_title = title.clone();
        controls = controls.child(action(
            "delete",
            "删除",
            p,
            can_use,
            cx,
            move |this, window, cx| {
                this.confirm_queue_delete(DeleteTarget::Job(id), delete_title.clone(), window, cx);
            },
        ));

        card(p)
            .id(SharedString::from(job.id.to_string()))
            .ml_4()
            .child(
                row()
                    .justify_between()
                    .child(
                        row()
                            .min_w_0()
                            .child(
                                Checkbox::new("check-job")
                                    .checked(self.queue.checked.contains(&id))
                                    .on_click(cx.listener(move |app, checked: &bool, _, cx| {
                                        if *checked {
                                            app.queue.checked.insert(id);
                                        } else {
                                            app.queue.checked.remove(&id);
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(div().min_w_0().child(title)),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(if filter == Filter::Failed {
                                p.danger
                            } else {
                                p.muted
                            })
                            .child(
                                if job.phase == JobPhase::Completed && filter == Filter::Failed {
                                    "视频已完成 · 附件失败"
                                } else {
                                    phase_name(job.phase)
                                },
                            ),
                    ),
            )
            .when_some(job.plan.as_ref(), |view, plan| {
                let dimension =
                    |value: Option<u32>| value.map_or_else(|| "未知".into(), |n| n.to_string());
                view.child(note(
                    format!(
                        "视频尺寸：{} × {} · {} · MP4",
                        dimension(plan.video.width),
                        dimension(plan.video.height),
                        plan.video.codec
                    ),
                    p,
                ))
            })
            .when(show_transfer && job.phase != JobPhase::Completed, |view| {
                let (ratio, label) = transfer_progress(job.downloaded, job.total);
                view.child(progress_track(ratio, p)).child(note(label, p))
            })
            .when_some(error, |view, error| {
                view.child(
                    div()
                        .text_sm()
                        .text_color(p.danger)
                        .child(backend::error_message(error)),
                )
                .child(row().child(note(backend::error_code(error), p)).child(
                    button("error-details", "错误信息", p, false).on_click(cx.listener(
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
            .children(job.components.iter().filter_map(|component| {
                if component.error.is_some() {
                    Some(
                        div()
                            .text_sm()
                            .text_color(p.danger)
                            .child(format!("{} 下载失败", component.name)),
                    )
                } else {
                    component
                        .path
                        .as_ref()
                        .map(|path| note(format!("{} · {}", component.name, extension(path)), p))
                }
            }))
            .child(controls)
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
            Outcome::OutputInfo(info) if self.page == Page::Downloads && !self.closing => {
                let p = self.palette();
                window.open_dialog(cx, move |dialog, window, _| {
                    dialog
                        .width((window.viewport_size().width - px(64.)).min(px(560.)))
                        .title("媒体信息")
                        .alert()
                        .button_props(DialogButtonProps::default().ok_text("关闭"))
                        .child(render_media_info(&info, p, window))
                });
            }
            Outcome::OutputInfo(_) => {}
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

fn extension(path: &Path) -> &str {
    path.extension()
        .and_then(|part| part.to_str())
        .unwrap_or("格式未知")
}

fn output_integrity(info: &OutputInfo) -> &'static str {
    if info.media.is_some() {
        "文件完整性校验通过：重新计算的 SHA-256 和文件大小均与记录一致。"
    } else {
        "没有可检查的输出文件，无法校验文件完整性。"
    }
}

fn render_media_info(info: &OutputInfo, p: Palette, window: &Window) -> impl IntoElement {
    div()
        .id("queue-media-scroll")
        .flex()
        .flex_col()
        .gap_2()
        .overflow_y_scroll()
        .max_h(window.viewport_size().height * 0.55)
        .when_some(info.output.as_ref(), |view, path| {
            view.child(div().child(path.display().to_string()))
        })
        .child(note(output_integrity(info), p))
        .when_some(info.media.as_ref(), |view, media| {
            view.child(note(
                format!("容器：{}", media.format.as_deref().unwrap_or("未知")),
                p,
            ))
            .children(media.streams.iter().map(|stream| {
                let kind = match stream.media_type.as_str() {
                    "video" => "视频",
                    "audio" => "音频",
                    "subtitle" => "字幕",
                    kind => kind,
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(format!("{kind} · {}", stream.codec))
                    .when_some(stream.width.zip(stream.height), |view, (width, height)| {
                        view.child(note(format!("实际尺寸：{width} × {height}"), p))
                    })
                    .when_some(
                        stream
                            .frame_rate_num
                            .zip(stream.frame_rate_den)
                            .filter(|&(_, denominator)| denominator > 0),
                        |view, (num, den)| {
                            view.child(note(format!("帧率：{:.3}", num as f64 / den as f64), p))
                        },
                    )
            }))
        })
        .children(info.components.iter().map(|component| {
            if let Some(error) = &component.error {
                div().text_sm().text_color(p.danger).child(format!(
                    "{}：{}",
                    component.name,
                    backend::error_message(error)
                ))
            } else {
                note(
                    format!(
                        "{}：{}",
                        component.name,
                        component.path.as_deref().map_or("没有文件", extension)
                    ),
                    p,
                )
            }
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bili_core::{
        Aid, Cid, DownloadContext, EpisodeId, MergePolicy, PartRef, RepresentationKey, SeasonId,
        StreamPlan, StreamTopology,
    };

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
            assert_eq!(groups[0].kind, Some(SearchCategory::Video));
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
    fn group_progress_requires_positive_totals_and_an_in_range_sum() {
        let mut done = test_job(1, None, JobPhase::Completed, None);
        done.downloaded = 100;
        done.total = Some(100);
        for (downloaded, total, bytes_total, fill) in [
            (50, Some(100), Some(200), Some(0.75)),
            (50, None, None, None),
            (0, Some(0), Some(100), None),
            (101, Some(100), Some(200), None),
        ] {
            let mut active = test_job(2, None, JobPhase::Downloading, None);
            active.downloaded = downloaded;
            active.total = total;
            let group = Group {
                key: "av1".into(),
                title: "project".into(),
                kind: None,
                jobs: vec![&done, &active],
            };
            assert_eq!(
                group_progress(&group),
                GroupProgress {
                    done_eps: 1,
                    total_eps: 2,
                    bytes_done: 100 + downloaded,
                    bytes_total,
                    fill,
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
        for total in [None, Some(0)] {
            assert_eq!(
                transfer_progress(1536, total),
                (None, "已下载 1.5 KiB · 总大小未知".into())
            );
        }
    }

    #[test]
    fn progress_shows_transfer_percentage_and_actual_byte_resets() {
        assert_eq!(
            transfer_progress(2048, Some(2048)),
            (Some(1.0), "已下载 2.0 KiB / 2.0 KiB · 100%".into())
        );
        assert_eq!(
            transfer_progress(1024, Some(2048)),
            (Some(0.5), "已下载 1.0 KiB / 2.0 KiB · 50%".into())
        );
        assert!(transfer_progress(2047, Some(2048)).1.ends_with(" · 99%"));
        assert_eq!(
            transfer_progress(3072, Some(2048)),
            (None, "已下载 3.0 KiB · 总大小未知".into())
        );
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
            "文件完整性校验通过：重新计算的 SHA-256 和文件大小均与记录一致。"
        );
    }
}
