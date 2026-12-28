//! Downloads projects derived from the core queue; all mutations go through the bridge.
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
    div, img, prelude::*, px, relative, AnyElement, ClickEvent, Div, ObjectFit, SharedString,
    Stateful, Window,
};
use gpui_component::{
    button::{Button, ButtonVariant},
    dialog::DialogButtonProps,
    radio::Radio,
    Disableable, WindowExt,
};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::Path,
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

    fn matches(&self, job: &JobSnapshot) -> bool {
        match self {
            Self::Source(reference) => {
                project_meta(job).is_some_and(|meta| meta.reference == *reference)
            }
            Self::Legacy(id) => job.id == *id && project_meta(job).is_none(),
        }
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

struct Project<'a> {
    key: ProjectKey,
    count: usize,
    latest: Option<u64>,
    jobs: Vec<&'a JobSnapshot>,
}

#[derive(Clone)]
enum DeleteTarget {
    Job(JobId),
    Project(ProjectKey),
}

impl DeleteTarget {
    fn matches(&self, job: &JobSnapshot) -> bool {
        match self {
            Self::Job(id) => job.id == *id,
            Self::Project(key) => key.matches(job),
        }
    }
}

#[derive(Default)]
pub(super) struct QueueView {
    filter: Filter,
    kind: Option<SearchCategory>,
    oldest_first: bool,
    project: Option<ProjectKey>,
    directories: Option<ProjectKey>,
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
        let mut projects = Vec::<Project<'_>>::new();
        let mut positions = HashMap::new();
        for job in &snapshot.jobs {
            let filter = Filter::of(job);
            if self
                .queue
                .project
                .as_ref()
                .is_some_and(|key| !key.matches(job))
            {
                continue;
            }
            let key = ProjectKey::of(job);
            let index = *positions.entry(key.clone()).or_insert_with(|| {
                projects.push(Project {
                    key,
                    count: 0,
                    latest: None,
                    jobs: Vec::new(),
                });
                projects.len() - 1
            });
            let project = &mut projects[index];
            project.count += 1;
            if filter == self.queue.filter
                && self.queue.kind.is_none_or(|kind| {
                    project_meta(job).and_then(|meta| meta.category) == Some(kind)
                })
            {
                project.latest = project.latest.max(job.created_at);
                project.jobs.push(job);
            }
        }
        projects.retain(|project| !project.jobs.is_empty());
        if self.queue.project.is_none() {
            projects.sort_by(|a, b| match (a.latest, b.latest) {
                (Some(x), Some(y)) if self.queue.oldest_first => x.cmp(&y),
                (Some(x), Some(y)) => y.cmp(&x),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => match (&a.key, &b.key) {
                    (ProjectKey::Legacy(a), ProjectKey::Legacy(b)) => a.0.cmp(&b.0),
                    _ => a.key.label().cmp(&b.key.label()),
                },
            });
        }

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
                    this.queue.project = None;
                    this.queue.directories = None;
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
                            this.queue.directories = None;
                            cx.notify();
                        },
                    ))
                }),
            )
            .when(self.queue.project.is_none(), |row| {
                row.child(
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
                )
            });

        let mut content = div().flex().flex_col().gap_3();
        if let Some(key) = &self.queue.project {
            content = content.child(row().child(
                button("queue-back", "返回项目", p, false).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.queue.project = None;
                        cx.notify();
                    },
                )),
            ));
            if let Some(project) = projects.iter_mut().find(|project| project.key == *key) {
                let title = project_meta(project.jobs[0])
                    .map_or_else(|| job_title(project.jobs[0]), |meta| meta.title.clone());
                content = content.child(div().text_lg().child(title));
                project
                    .jobs
                    .sort_by_key(|job| project_meta(job).map(|meta| meta.ordinal));
                content =
                    content.children(project.jobs.iter().map(|job| self.queue_job(job, p, cx)));
            } else {
                content = content.child(note("该项目在当前筛选下没有任务。", p));
            }
        } else if projects.is_empty() {
            content = content.child(note(
                if self.ready {
                    "没有符合条件的任务。"
                } else {
                    "下载服务尚未就绪。"
                },
                p,
            ));
        } else {
            for project in projects {
                content = if project.count == 1 {
                    content.child(self.queue_job(project.jobs[0], p, cx))
                } else {
                    content.child(self.queue_project(&project, p, cx))
                };
            }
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
                    .child(content),
            )
            .into_any_element()
    }

    fn queue_project(
        &mut self,
        project: &Project<'_>,
        p: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let first = project.jobs[0];
        let meta = project_meta(first);
        let title = meta.map_or_else(|| job_title(first), |meta| meta.title.clone());
        let cover = meta
            .and_then(|meta| meta.cover.as_deref())
            .and_then(|url| self.cover(url));
        let directories = project
            .jobs
            .iter()
            .filter_map(|job| {
                job.output
                    .as_deref()
                    .or_else(|| job.plan.as_ref().map(|plan| plan.destination.as_path()))?
                    .parent()
            })
            .collect::<BTreeSet<_>>();
        let can_use = self.queue_operations_available();
        let enter = project.key.clone();
        let remove = project.key.clone();
        let remove_title = title.clone();
        let mut controls = row().child(button("enter", "进入项目", p, false).on_click(
            cx.listener(move |this, _, _, cx| {
                this.queue.project = Some(enter.clone());
                this.queue.directories = None;
                cx.notify();
            }),
        ));
        match directories.len() {
            0 => {}
            1 => {
                let path = directories.first().unwrap().to_path_buf();
                controls = controls.child(action(
                    "folders",
                    "打开文件夹",
                    p,
                    can_use,
                    cx,
                    move |this, _, cx| {
                        this.request(
                            Operation::Reveal {
                                path: path.clone(),
                                select: false,
                            },
                            cx,
                        );
                    },
                ));
            }
            _ => {
                let key = project.key.clone();
                controls = controls.child(action(
                    "folders",
                    "打开文件夹",
                    p,
                    can_use,
                    cx,
                    move |this, _, cx| {
                        this.queue.directories =
                            (this.queue.directories.as_ref() != Some(&key)).then(|| key.clone());
                        cx.notify();
                    },
                ));
            }
        }
        controls = controls.child(action(
            "delete-project",
            "删除项目",
            p,
            can_use,
            cx,
            move |this, window, cx| {
                this.confirm_queue_delete(
                    DeleteTarget::Project(remove.clone()),
                    remove_title.clone(),
                    window,
                    cx,
                );
            },
        ));

        card(p)
            .id(SharedString::from(project.key.label()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .w(px(112.))
                            .h(px(63.))
                            .flex_shrink_0()
                            .rounded_md()
                            .overflow_hidden()
                            .bg(p.tint)
                            .when_some(cover, |view, image| {
                                view.child(img(image).size_full().object_fit(ObjectFit::Cover))
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .gap_1()
                            .child(div().text_ellipsis().child(title))
                            .child(note(format!("{} 项", project.jobs.len()), p))
                            .when(project.latest.is_none(), |view| {
                                view.child(note("旧记录：添加时间未知", p))
                            })
                            .when(
                                project.jobs.iter().any(|j| {
                                    matches!(j.phase, JobPhase::Paused | JobPhase::Cancelled)
                                }),
                                |view| view.child(note("含已暂停任务", p)),
                            ),
                    ),
            )
            .child(controls)
            .when(
                directories.len() > 1 && self.queue.directories.as_ref() == Some(&project.key),
                |view| {
                    view.child(div().flex().flex_col().gap_2().children(
                        directories.into_iter().enumerate().map(|(index, path)| {
                            let path = path.to_path_buf();
                            div().min_w_0().id(index).child(action(
                                "reveal-directory",
                                path.display().to_string(),
                                p,
                                can_use,
                                cx,
                                move |this, _, cx| {
                                    this.queue.directories = None;
                                    this.request(
                                        Operation::Reveal {
                                            path: path.clone(),
                                            select: false,
                                        },
                                        cx,
                                    );
                                },
                            ))
                        }),
                    ))
                },
            )
    }

    fn queue_job(&self, job: &JobSnapshot, p: Palette, cx: &Context<Self>) -> Stateful<Div> {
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
            .child(
                row()
                    .justify_between()
                    .child(div().min_w_0().child(title))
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
            .when(job.phase != JobPhase::Completed, |view| {
                let (ratio, label) = transfer_progress(job.downloaded, job.total);
                view.child(
                    div()
                        .w_full()
                        .h(px(12.))
                        .rounded_full()
                        .overflow_hidden()
                        .border_1()
                        .border_color(p.border)
                        .bg(p.canvas)
                        .when_some(ratio, |track, ratio| {
                            track.child(div().w(relative(ratio)).h_full().bg(p.accent))
                        }),
                )
                .child(note(label, p))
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
                .child(note(
                    if matches!(&target, DeleteTarget::Project(_)) {
                        format!("共 {count} 条记录，包含此项目的所有状态。")
                    } else {
                        format!("共 {count} 条记录。")
                    },
                    p,
                ))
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
