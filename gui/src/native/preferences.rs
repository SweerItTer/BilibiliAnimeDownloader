use super::{
    widgets::{action_button, heading, Palette},
    App, Page,
};
use crate::{
    backend::{self, Operation, Outcome},
    prefs::{
        parse_download_threads, sanitize_download_rate, AppearanceMode, BackgroundScope, GuiPrefs,
        UpdateChannel, DOWNLOAD_THREADS_ERROR, THEMES,
    },
    update::{self, Status},
};
use bili_core::{
    auth::{ProfileValidity, QrStatus},
    AuthSnapshot, SearchCategory,
};
use gpui::{
    div, img, prelude::*, px, relative, AnyElement, Context, Div, DragMoveEvent, ElementId,
    EmptyView, Entity, KeyDownEvent, MouseButton, ObjectFit, PathPromptOptions, Pixels, Point,
    RenderImage, SharedString, Size, Stateful, Task, Window,
};
use gpui_component::{
    input::{Input, InputEvent, InputState},
    slider::{Slider, SliderEvent, SliderState},
    switch::Switch,
};
use image::{imageops, RgbaImage};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const UNCROPPED: [f32; 4] = [0., 0., 1., 1.];
const MIN_CROP: f32 = 0.02;

#[derive(Clone, Copy)]
enum PreferenceSlider {
    Transparency,
    Brightness,
    Blur,
    Scale,
}

impl PreferenceSlider {
    const ALL: [Self; 4] = [
        Self::Transparency,
        Self::Brightness,
        Self::Blur,
        Self::Scale,
    ];

    fn limits(self) -> (f32, f32, f32) {
        match self {
            Self::Transparency | Self::Blur => (0., 100., 1.),
            Self::Brightness => (20., 100., 1.),
            Self::Scale => (80., 130., 5.),
        }
    }

    fn value(self, prefs: &GuiPrefs) -> f32 {
        match self {
            Self::Transparency => 100. - prefs.opacity,
            Self::Brightness => prefs.background_brightness,
            Self::Blur => prefs.blur,
            Self::Scale => prefs.ui_scale * 100.,
        }
    }
}

#[derive(Clone, Copy)]
enum CropPart {
    Body,
    Corner { right: bool, bottom: bool },
}

#[derive(Clone, Copy)]
struct CropDrag {
    initial: [f32; 4],
    part: CropPart,
}

impl CropDrag {
    fn adjusted(self, dx: f32, dy: f32) -> [f32; 4] {
        fn resize(start: f32, length: f32, delta: f32, trailing: bool) -> (f32, f32) {
            let end = (start + length).min(1.);
            if trailing {
                (
                    start,
                    (length + delta).clamp(MIN_CROP, (1. - start).max(MIN_CROP)),
                )
            } else {
                let new_start = (start + delta).clamp(0., (end - MIN_CROP).max(0.));
                (new_start, (end - new_start).max(MIN_CROP))
            }
        }

        let [x, y, w, h] = self.initial;
        match self.part {
            CropPart::Body => [(x + dx).clamp(0., 1. - w), (y + dy).clamp(0., 1. - h), w, h],
            CropPart::Corner { right, bottom } => {
                let (x, w) = resize(x, w, dx, right);
                let (y, h) = resize(y, h, dy, bottom);
                [x, y, w, h]
            }
        }
    }
}

#[derive(Clone, PartialEq)]
struct BackgroundKey {
    path: PathBuf,
    crop: [f32; 4],
    blur: f32,
    brightness: f32,
}

struct BackgroundImages {
    source: Arc<RgbaImage>,
    preview: Arc<RenderImage>,
    painted: Arc<RenderImage>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AccountAction {
    Login,
    Select,
    Logout,
    Restore,
}

pub(super) struct PreferencesView {
    output: Entity<InputState>,
    rate: Entity<InputState>,
    threads: Entity<InputState>,
    inputs_initialized: bool,
    section: usize,
    crop: Option<[f32; 4]>,
    crop_press: Point<Pixels>,
    sliders: [Entity<SliderState>; 4],
    background_save: Option<Task<()>>,
    background_loading: bool,
    background_key: Option<BackgroundKey>,
    background_images: Option<BackgroundImages>,
    background_error: Option<String>,
    adding: bool,
    remember: bool,
    confirm_logout: bool,
    action: Option<AccountAction>,
    cancelling: bool,
    qr: Option<Arc<RenderImage>>,
    qr_status: Option<QrStatus>,
    deadline: Option<Instant>,
}

impl PreferencesView {
    pub(super) fn new(window: &mut Window, cx: &mut Context<App>, opacity: f32) -> Self {
        let sliders = PreferenceSlider::ALL.map(|kind| {
            let (min, max, step) = kind.limits();
            let slider = cx.new(|_| SliderState::new().min(min).max(max).step(step));
            cx.subscribe(&slider, move |app, _, &SliderEvent::Change(value), cx| {
                app.change_preference_slider(kind, value.start(), cx);
            })
            .detach();
            slider
        });
        sliders[PreferenceSlider::Transparency as usize].update(cx, |slider, cx| {
            slider.set_value(100. - opacity, window, cx);
        });
        let threads = cx.new(|cx| InputState::new(window, cx).placeholder("1–128"));
        cx.subscribe_in(&threads, window, |_, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        Self {
            output: cx.new(|cx| InputState::new(window, cx).placeholder("输入绝对路径")),
            rate: cx.new(|cx| InputState::new(window, cx).placeholder("MiB/s")),
            threads,
            inputs_initialized: false,
            section: 0,
            crop: None,
            crop_press: Point::default(),
            sliders,
            background_save: None,
            background_loading: false,
            background_key: None,
            background_images: None,
            background_error: None,
            adding: false,
            remember: false,
            confirm_logout: false,
            action: None,
            cancelling: false,
            qr: None,
            qr_status: None,
            deadline: None,
        }
    }

    pub(super) fn background(
        &mut self,
        prefs: &GuiPrefs,
        cx: &mut Context<App>,
    ) -> Option<Arc<RenderImage>> {
        let Some(path) = &prefs.background else {
            self.background_key = None;
            self.background_images = None;
            self.background_error = None;
            return None;
        };
        let key = BackgroundKey {
            path: path.clone(),
            crop: prefs.crop,
            blur: prefs.blur,
            brightness: prefs.background_brightness,
        };
        let same_file = self
            .background_key
            .as_ref()
            .is_some_and(|old| old.path == *path);
        if !self.background_loading && self.background_key.as_ref() != Some(&key) {
            self.background_loading = true;
            let cached = self
                .background_images
                .as_ref()
                .filter(|_| same_file)
                .map(|images| (images.source.clone(), images.preview.clone()));
            let executor = cx.background_executor().clone();
            cx.spawn(async move |app, cx| {
                let (key, result) = executor
                    .spawn(async move {
                        let result = load_background(&key, cached);
                        (key, result)
                    })
                    .await;
                let _ = app.update(cx, |app, cx| {
                    let state = &mut app.settings;
                    state.background_loading = false;
                    if app.prefs.background.as_ref() == Some(&key.path) {
                        state.background_key = Some(key);
                        match result {
                            Ok(images) => {
                                state.background_images = Some(images);
                                state.background_error = None;
                            }
                            Err(error) => {
                                state.background_images = None;
                                state.background_error = Some(error);
                            }
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        self.background_images
            .as_ref()
            .filter(|_| same_file)
            .map(|images| images.painted.clone())
    }

    fn clear_qr(&mut self) {
        self.qr = None;
        self.deadline = None;
        self.qr_status = None;
    }
}

fn render_image(mut image: RgbaImage) -> Arc<RenderImage> {
    for pixel in image.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new([image::Frame::new(image)]))
}

fn load_background(
    key: &BackgroundKey,
    cached: Option<(Arc<RgbaImage>, Arc<RenderImage>)>,
) -> Result<BackgroundImages, String> {
    let (source, preview) = if let Some(cached) = cached {
        cached
    } else {
        let metadata = std::fs::metadata(&key.path).map_err(|_| "无法读取图片文件。")?;
        if !metadata.is_file() || metadata.len() > 64 * 1024 * 1024 {
            return Err("图片不存在，或文件超过 64 MiB。".into());
        }
        let reader = || {
            image::ImageReader::open(&key.path)
                .and_then(|reader| reader.with_guessed_format())
                .map_err(|_| "无法读取图片文件。")
        };
        let probe = reader()?;
        if !matches!(
            probe.format(),
            Some(image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP)
        ) {
            return Err("请选择 PNG、JPEG 或 WebP 图片。".into());
        }
        let (w, h) = probe.into_dimensions().map_err(|_| "无法读取图片尺寸。")?;
        if w < 64 || h < 64 || u64::from(w) * u64::from(h) > 40_000_000 {
            return Err("图片尺寸不受支持（至少 64×64，最多 4000 万像素）。".into());
        }
        let mut decoder = reader()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(w);
        limits.max_image_height = Some(h);
        decoder.limits(limits);
        let decoded = decoder.decode().map_err(|_| "无法解码该图片。")?;
        let preview = render_image(decoded.thumbnail(760, 540).into_rgba8());
        (Arc::new(decoded.into_rgba8()), preview)
    };
    let [x, y, w, h] = key.crop;
    let (sw, sh) = source.dimensions();
    let x = ((x * sw as f32).round() as u32).min(sw - 1);
    let y = ((y * sh as f32).round() as u32).min(sh - 1);
    let w = ((w * sw as f32).round() as u32).clamp(1, sw - x);
    let h = ((h * sh as f32).round() as u32).clamp(1, sh - y);
    let crop = imageops::crop_imm(&*source, x, y, w, h);
    let limit = if key.blur > 0.5 { 720 } else { 1600 };
    let longest = w.max(h);
    let mut result = if longest > limit {
        imageops::resize(
            &*crop,
            (w * limit / longest).max(1),
            (h * limit / longest).max(1),
            imageops::FilterType::Triangle,
        )
    } else {
        crop.to_image()
    };
    if key.blur > 0.5 {
        result = imageops::blur(
            &result,
            key.blur / 100. * result.width().max(result.height()) as f32 / 24.,
        );
    }
    if key.brightness < 100. {
        for pixel in result.pixels_mut() {
            for channel in &mut pixel.0[..3] {
                *channel = (f32::from(*channel) * key.brightness / 100.).round() as u8;
            }
        }
    }
    Ok(BackgroundImages {
        source,
        preview,
        painted: render_image(result),
    })
}

fn make_qr(url: &str) -> Option<Arc<RenderImage>> {
    let qr = qrcode::QrCode::new(url.as_bytes()).ok()?;
    let modules = qr.width() as u32 + 8;
    let scale = (232 / modules).max(1);
    let picture = RgbaImage::from_fn(modules * scale, modules * scale, |x, y| {
        let (x, y) = (x / scale, y / scale);
        let dark = x >= 4
            && y >= 4
            && x < modules - 4
            && y < modules - 4
            && qr[((x - 4) as usize, (y - 4) as usize)] == qrcode::Color::Dark;
        let value = if dark { 0 } else { 255 };
        image::Rgba([value, value, value, 255])
    });
    Some(render_image(picture))
}

fn stack() -> Div {
    div().flex().flex_col().gap_3().min_w_0()
}
fn row() -> Div {
    div().flex().flex_wrap().items_center().gap_2()
}
fn scroll(id: &'static str, content: Div) -> AnyElement {
    div()
        .id(id)
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .child(content)
        .into_any_element()
}
fn card(p: Palette) -> Div {
    stack().bg(p.surface).rounded_lg().p_4()
}
fn note(text: impl Into<SharedString>, p: Palette) -> Div {
    div().text_sm().text_color(p.muted).child(text.into())
}
fn label(text: impl Into<SharedString>) -> Div {
    div()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(text.into())
}
fn epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl App {
    fn preference_button(
        &self,
        id: impl Into<ElementId>,
        text: impl Into<SharedString>,
        primary: bool,
        enabled: bool,
        cx: &mut Context<Self>,
        f: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        action_button(id, text, self.palette(), primary, enabled).when(enabled, |element| {
            element.on_click(cx.listener(move |app, _, window, cx| {
                f(app, window, cx);
                cx.notify();
            }))
        })
    }

    fn preference_switch(
        &self,
        id: &'static str,
        text: &'static str,
        checked: bool,
        cx: &mut Context<Self>,
        change: fn(&mut Self, bool),
    ) -> impl IntoElement {
        let p = self.palette();
        let update = move |app: &mut Self, checked, cx: &mut Context<Self>| {
            change(app, checked);
            app.persist(cx);
        };
        div()
            .id((id, 0usize))
            .focusable()
            .tab_stop(true)
            .rounded(px(4.))
            .border_1()
            .border_color(gpui::rgba(0))
            .focus(move |el| el.border_color(p.accent))
            // Switch handles pointer input; the focusable wrapper supplies Enter and Space.
            .on_click(cx.listener(move |app, click, _, cx| {
                if matches!(click, gpui::ClickEvent::Keyboard(_)) {
                    update(app, !checked, cx);
                }
            }))
            .child(
                Switch::new(id)
                    .label(text)
                    .checked(checked)
                    .on_click(cx.listener(move |app, checked, _, cx| update(app, *checked, cx))),
            )
    }

    fn choose_path(&mut self, background: bool, window: &Window, cx: &mut Context<Self>) {
        self.native_picker_open = true;
        let prompt = if background {
            "选择背景图片"
        } else {
            "选择默认下载目录"
        };
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: background,
            directories: !background,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |app, cx| {
            let reply = picker.await;
            let _ = app.update_in(cx, |app, window, cx| {
                app.native_picker_open = false;
                match reply {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            if background {
                                app.settings.background_key = None;
                                app.settings.crop = None;
                                app.prefs.background = Some(path);
                                app.prefs.crop = UNCROPPED;
                                app.persist(cx);
                            } else {
                                app.settings.output.update(cx, |input, cx| {
                                    input.set_value(path.display().to_string(), window, cx)
                                });
                                app.request(Operation::ValidateOutput(path), cx);
                            }
                        }
                    }
                    Ok(Ok(None)) => {}
                    _ => app.error = Some(format!("无法打开系统对话框：{prompt}。")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_preferences(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.settings.inputs_initialized {
            self.settings.inputs_initialized = true;
            self.settings.output.update(cx, |input, cx| {
                input.set_value(self.output.display().to_string(), window, cx)
            });
            self.settings.rate.update(cx, |input, cx| {
                input.set_value(self.prefs.default_download_rate_mib.to_string(), window, cx)
            });
            self.settings.threads.update(cx, |input, cx| {
                input.set_value(self.prefs.default_download_threads.to_string(), window, cx)
            });
            self.sync_preference_sliders(window, cx);
        }
        let p = self.palette();
        let mut tabs = row();
        for (index, text) in ["外观", "背景", "下载", "界面", "隐私"]
            .into_iter()
            .enumerate()
        {
            tabs = tabs.child(self.preference_button(
                ("prefs-section", index),
                text,
                self.settings.section == index,
                true,
                cx,
                move |app, _, _| app.settings.section = index,
            ));
        }
        let section = match self.settings.section {
            0 => self.render_appearance(cx),
            1 => self.render_background(cx),
            2 => self.render_download_prefs(cx),
            3 => self.render_layout(cx),
            _ => card(p)
                .child(heading("本地与隐私", p))
                .child(note(
                    "偏好保存在本机，不包含账号凭据或二维码。启动不自动搜索或恢复下载。",
                    p,
                ))
                .child(note(
                    "登录凭据按登录方式选择内存或系统凭据库；关闭窗口时暂停任务并保存可恢复状态。",
                    p,
                ))
                .child(note(format!("状态目录：{}", self.state_dir.display()), p))
                .child(note(
                    "可使用 --state-dir <绝对目录> 隔离记录。不要与 CLI 同时写入同一状态目录。",
                    p,
                )),
        };
        scroll(
            "preferences-scroll",
            stack()
                .child(
                    row().justify_between().child(heading("设置", p)).child(
                        row()
                            .child(self.preference_button(
                                "account",
                                "账号",
                                false,
                                true,
                                cx,
                                |app, _, cx| app.open_account(None, cx),
                            ))
                            .child(self.preference_button(
                                "about",
                                "关于与更新",
                                false,
                                true,
                                cx,
                                |app, _, cx| app.navigate(Page::About, cx),
                            )),
                    ),
                )
                .child(tabs)
                .child(section),
        )
    }

    fn render_appearance(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let mut modes = row();
        for (index, (mode, text)) in [
            (AppearanceMode::System, "跟随系统"),
            (AppearanceMode::Light, "浅色"),
            (AppearanceMode::Dark, "深色"),
        ]
        .into_iter()
        .enumerate()
        {
            modes = modes.child(self.preference_button(
                ("appearance", index),
                text,
                self.prefs.appearance == mode,
                true,
                cx,
                move |app, _, cx| {
                    app.prefs.appearance = mode;
                    app.persist(cx);
                },
            ));
        }
        let mut accents = row();
        for preset in THEMES.iter() {
            accents = accents.child(self.preference_button(
                preset.id,
                preset.name,
                self.prefs.theme == preset.id,
                true,
                cx,
                move |app, _, cx| {
                    app.prefs.theme = preset.id.into();
                    app.persist(cx);
                },
            ));
        }
        card(p)
            .child(heading("外观", p))
            .child(label("外观模式"))
            .child(modes)
            .child(label("主题色"))
            .child(accents)
            .child(row().child(self.preference_button(
                "appearance-reset",
                "恢复默认外观",
                false,
                true,
                cx,
                |app, window, cx| {
                    let default = GuiPrefs::default();
                    app.prefs.theme = default.theme;
                    app.prefs.appearance = default.appearance;
                    app.prefs.background = default.background;
                    app.prefs.crop = default.crop;
                    app.prefs.opacity = default.opacity;
                    drop(app.settings.background_save.take());
                    app.prefs.blur = default.blur;
                    app.prefs.background_brightness = default.background_brightness;
                    app.prefs.background_scope = default.background_scope;
                    app.prefs.reduced_motion = default.reduced_motion;
                    app.prefs.compact = default.compact;
                    app.prefs.ui_scale = default.ui_scale;
                    app.prefs.start_page = default.start_page;
                    app.prefs.confirm_close = default.confirm_close;
                    app.settings.crop = None;
                    app.sync_preference_sliders(window, cx);
                    app.persist(cx);
                },
            )))
    }

    fn sync_preference_sliders(&self, window: &mut Window, cx: &mut Context<Self>) {
        for kind in PreferenceSlider::ALL {
            self.settings.sliders[kind as usize].update(cx, |slider, cx| {
                slider.set_value(kind.value(&self.prefs), window, cx);
            });
        }
    }

    fn change_preference_slider(
        &mut self,
        kind: PreferenceSlider,
        value: f32,
        cx: &mut Context<Self>,
    ) {
        let (target, value) = match kind {
            PreferenceSlider::Transparency => (&mut self.prefs.opacity, 100. - value),
            PreferenceSlider::Brightness => (&mut self.prefs.background_brightness, value),
            PreferenceSlider::Blur => (&mut self.prefs.blur, value),
            PreferenceSlider::Scale => {
                // Keep the layout unchanged until the user applies the draft.
                cx.notify();
                return;
            }
        };
        if *target == value {
            return;
        }
        *target = value;
        cx.notify();

        // Repaint immediately; only the last change needs a disk write.
        let delay = cx.background_executor().timer(Duration::from_millis(200));
        self.settings.background_save = Some(cx.spawn(async move |app, cx| {
            delay.await;
            let _ = app.update(cx, |app, _| {
                if !app.closing {
                    app.prefs.save();
                }
            });
        }));
    }

    fn render_preference_slider(
        &self,
        kind: PreferenceSlider,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let slider = &self.settings.sliders[kind as usize];
        let value = slider.read(cx).value().start();
        let (id, title) = match kind {
            PreferenceSlider::Transparency => ("background-opacity", "背景图透明度"),
            PreferenceSlider::Brightness => ("background-brightness", "亮度"),
            PreferenceSlider::Blur => ("background-blur", "模糊程度"),
            PreferenceSlider::Scale => ("ui-scale", "界面缩放"),
        };
        div()
            .id(id)
            .focusable()
            .tab_stop(true)
            .rounded(px(4.))
            .border_1()
            .border_color(gpui::rgba(0))
            .focus(move |el| el.border_color(p.accent))
            .px_2()
            .py_1()
            .on_key_down(cx.listener(move |app, event: &KeyDownEvent, window, cx| {
                let slider = &app.settings.sliders[kind as usize];
                let (min, max, step) = kind.limits();
                let current = slider.read(cx).value().start();
                let value = match event.keystroke.key.as_str() {
                    "left" | "down" => (current - step).max(min),
                    "right" | "up" => (current + step).min(max),
                    "home" => min,
                    "end" => max,
                    _ => return,
                };
                slider.update(cx, |slider, cx| slider.set_value(value, window, cx));
                app.change_preference_slider(kind, value, cx);
                cx.stop_propagation();
            }))
            .child(
                row()
                    .justify_between()
                    .child(label(title))
                    .child(label(format!("{value:.0}%"))),
            )
            .child(Slider::new(slider).bg(p.accent).text_color(p.accent))
            .when(matches!(kind, PreferenceSlider::Transparency), |control| {
                control.child(
                    row()
                        .justify_between()
                        .child(note("0% 最明显", p))
                        .child(note("100% 隐藏", p)),
                )
            })
    }

    fn crop_target(
        &self,
        id: usize,
        drag: CropDrag,
        size: Size<Pixels>,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let app = cx.entity().downgrade();
        div()
            .id(("crop-target", id))
            .absolute()
            .border_2()
            .border_color(p.accent)
            .block_mouse_except_scroll()
            .focusable()
            .tab_stop(true)
            .focus(move |el| el.border_color(p.on_accent))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, event: &gpui::MouseDownEvent, _, _| {
                    app.settings.crop_press = event.position;
                }),
            )
            .on_drag(drag, move |drag, _, window, cx| {
                // Include the movement that crossed GPUI's drag threshold.
                let _ = app.update(cx, |app, cx| {
                    app.move_crop(*drag, window.mouse_position(), size, cx);
                });
                cx.new(|_| EmptyView)
            })
            .on_key_down(cx.listener(move |app, event: &KeyDownEvent, _, cx| {
                let delta = match event.keystroke.key.as_str() {
                    "left" => (-MIN_CROP, 0.),
                    "right" => (MIN_CROP, 0.),
                    "up" => (0., -MIN_CROP),
                    "down" => (0., MIN_CROP),
                    _ => return,
                };
                if let Some(crop) = &mut app.settings.crop {
                    *crop = CropDrag {
                        initial: *crop,
                        part: drag.part,
                    }
                    .adjusted(delta.0, delta.1);
                    cx.notify();
                    cx.stop_propagation();
                }
            }))
    }

    fn move_crop(
        &mut self,
        drag: CropDrag,
        position: Point<Pixels>,
        size: Size<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if let Some(crop) = &mut self.settings.crop {
            let delta = position - self.settings.crop_press;
            let next = drag.adjusted(delta.x / size.width, delta.y / size.height);
            if *crop != next {
                *crop = next;
                cx.notify();
            }
        }
    }

    fn render_crop_preview(
        &self,
        images: &BackgroundImages,
        crop: [f32; 4],
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let [x, y, w, h] = crop;
        let (source_w, source_h) = images.source.dimensions();
        let aspect = source_w as f32 / source_h as f32;
        let width = (260. * aspect).min(420.);
        let height = width / aspect;
        let size = gpui::size(px(width), px(height));
        let handle = 14_f32.min(width / 3.).min(height / 3.);
        let shadow = |x, y, w, h| {
            div()
                .absolute()
                .left(relative(x))
                .top(relative(y))
                .w(relative(w))
                .h(relative(h))
                .bg(gpui::rgba(0x00000066))
        };
        div()
            .relative()
            .w(size.width)
            .h(size.height)
            .on_drag_move(cx.listener(|app, event: &DragMoveEvent<CropDrag>, _, cx| {
                let drag = *event.drag(cx);
                app.move_crop(drag, event.event.position, event.bounds.size, cx);
            }))
            .child(
                img(images.preview.clone())
                    .size_full()
                    .object_fit(ObjectFit::Fill),
            )
            .child(shadow(0., 0., 1., y))
            .child(shadow(0., y + h, 1., (1. - y - h).max(0.)))
            .child(shadow(0., y, x, h))
            .child(shadow(x + w, y, (1. - x - w).max(0.), h))
            .child(
                self.crop_target(
                    0,
                    CropDrag {
                        initial: crop,
                        part: CropPart::Body,
                    },
                    size,
                    p,
                    cx,
                )
                .left(relative(x))
                .top(relative(y))
                .w(relative(w))
                .h(relative(h))
                .cursor_grab(),
            )
            .children(
                [(false, false), (true, false), (false, true), (true, true)]
                    .into_iter()
                    .enumerate()
                    .map(|(i, (right, bottom))| {
                        let left = if right {
                            (x + w) * width
                        } else {
                            x * width - handle
                        };
                        let top = if bottom {
                            (y + h) * height
                        } else {
                            y * height - handle
                        };
                        self.crop_target(
                            i + 1,
                            CropDrag {
                                initial: crop,
                                part: CropPart::Corner { right, bottom },
                            },
                            size,
                            p,
                            cx,
                        )
                        .left(px(left.clamp(0., width - handle)))
                        .top(px(top.clamp(0., height - handle)))
                        .size(px(handle))
                        .rounded(px(3.))
                        .bg(p.surface)
                        .when(right == bottom, |el| el.cursor_nwse_resize())
                        .when(right != bottom, |el| el.cursor_nesw_resize())
                    }),
            )
    }

    fn render_background(&mut self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let exists = self.prefs.background.is_some();
        let can_crop = self.settings.background_images.is_some()
            && self.settings.background_key.as_ref().map(|key| &key.path)
                == self.prefs.background.as_ref();
        let mut panel = card(p)
            .child(heading("背景图", p))
            .child(note(
                "只从本机读取图片，不上传、不联网；文件上限 64 MiB。",
                p,
            ))
            .child(note(
                self.prefs.background.as_ref().map_or_else(
                    || "尚未选择背景图片".into(),
                    |path| path.display().to_string(),
                ),
                p,
            ))
            .child(
                row()
                    .child(
                        self.preference_button(
                            "background-choose",
                            "选择图片",
                            true,
                            !self.native_picker_open,
                            cx,
                            |app, window, cx| app.choose_path(true, window, cx),
                        )
                        .flex_row_reverse()
                        .gap_2()
                        .child(crate::icons::glyph(
                            "icons/folder-open.svg",
                            if self.native_picker_open {
                                p.muted
                            } else {
                                p.on_accent
                            },
                        )),
                    )
                    .child(self.preference_button(
                        "background-crop",
                        "裁剪图片",
                        false,
                        can_crop,
                        cx,
                        |app, _, _| app.settings.crop = Some(app.prefs.crop),
                    ))
                    .child(
                        self.preference_button(
                            "background-remove",
                            "移除背景",
                            false,
                            exists,
                            cx,
                            |app, _, cx| {
                                app.prefs.background = None;
                                app.prefs.crop = UNCROPPED;
                                app.settings.crop = None;
                                app.persist(cx);
                            },
                        )
                        .flex_row_reverse()
                        .gap_2()
                        .child(crate::icons::glyph(
                            "icons/trash.svg",
                            if exists { p.text } else { p.muted },
                        )),
                    ),
            );
        if self.settings.background_loading {
            panel = panel.child(note("正在读取并处理图片…", p));
        }
        if let Some(error) = &self.settings.background_error {
            panel = panel.child(div().text_color(p.danger).child(error.clone()));
        }
        if let Some(crop) = self.settings.crop {
            if let Some(images) = self
                .settings
                .background_images
                .as_ref()
                .filter(|_| can_crop)
            {
                panel = panel
                    .child(label("裁剪预览"))
                    .child(note(
                        "拖动四角调整范围，拖动选区移动；也可用 Tab 和方向键微调。应用前不改变背景。",
                        p,
                    ))
                    .child(self.render_crop_preview(images, crop, p, cx));
                return panel.child(
                    row()
                        .child(self.preference_button(
                            "crop-apply",
                            "应用裁剪",
                            true,
                            true,
                            cx,
                            |app, _, cx| {
                                if let Some(crop) = app.settings.crop.take() {
                                    app.prefs.crop = crop;
                                    app.persist(cx);
                                }
                            },
                        ))
                        .child(self.preference_button(
                            "crop-reset",
                            "重置范围",
                            false,
                            true,
                            cx,
                            |app, _, _| app.settings.crop = Some(UNCROPPED),
                        ))
                        .child(self.preference_button(
                            "crop-cancel",
                            "取消裁剪",
                            false,
                            true,
                            cx,
                            |app, _, _| app.settings.crop = None,
                        )),
                );
            }
        }
        let mut scopes = row().child(label("铺放范围"));
        for (index, (scope, text)) in [
            (BackgroundScope::Full, "整个窗口"),
            (BackgroundScope::WithoutSidebar, "仅内容区"),
        ]
        .into_iter()
        .enumerate()
        {
            scopes = scopes.child(self.preference_button(
                ("background-scope", index),
                text,
                self.prefs.background_scope == scope,
                true,
                cx,
                move |app, _, cx| {
                    app.prefs.background_scope = scope;
                    app.persist(cx);
                },
            ));
        }
        panel.child(scopes).children(
            [
                PreferenceSlider::Transparency,
                PreferenceSlider::Brightness,
                PreferenceSlider::Blur,
            ]
            .map(|kind| self.render_preference_slider(kind, p, cx)),
        )
    }

    fn render_download_prefs(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let path = PathBuf::from(self.settings.output.read(cx).value().trim());
        let destination_ready =
            self.ready && !self.pending && !self.closing && !self.native_picker_open;
        let rate = self
            .settings
            .rate
            .read(cx)
            .value()
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|rate| (0. ..=crate::prefs::MAX_DOWNLOAD_RATE_MIB).contains(rate));
        let threads = parse_download_threads(self.settings.threads.read(cx).value().as_ref());
        card(p)
            .child(heading("默认下载位置", p))
            .child(note(
                "选择文件夹后立即应用；手动输入绝对路径后请点击「应用」。只影响后续新任务。",
                p,
            ))
            .child(Input::new(&self.settings.output))
            .child(
                row()
                    .child(self.preference_button(
                        "output-choose",
                        "选择默认文件夹",
                        false,
                        destination_ready,
                        cx,
                        |app, window, cx| app.choose_path(false, window, cx),
                    ))
                    .child(self.preference_button(
                        "output-apply",
                        "应用",
                        true,
                        destination_ready
                            && path.is_absolute()
                            && self.prefs.output.as_ref() != Some(&path),
                        cx,
                        move |app, _, cx| app.request(Operation::ValidateOutput(path.clone()), cx),
                    )),
            )
            .child(
                row()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(note(format!("当前生效：{}", self.output.display()), p)),
                    )
                    .child(self.preference_button(
                        "output-open",
                        "打开目录",
                        false,
                        destination_ready,
                        cx,
                        |app, _, cx| {
                            app.request(Operation::OpenOutputDirectory(app.output.clone()), cx);
                        },
                    )),
            )
            .child(label("默认下载限速（MiB/s）"))
            .child(
                row()
                    .child(div().w(px(170.)).child(Input::new(&self.settings.rate)))
                    .child(self.preference_button(
                        "rate-apply",
                        "应用默认限速",
                        true,
                        rate.is_some_and(|rate| rate != self.prefs.default_download_rate_mib),
                        cx,
                        move |app, _, cx| {
                            if let Some(rate) = rate {
                                app.prefs.default_download_rate_mib = sanitize_download_rate(rate);
                                app.persist(cx);
                            }
                        },
                    )),
            )
            .child(note(
                "0 不限速。新下载使用此默认值，可在下载的高级设置中修改。",
                p,
            ))
            .when(rate.is_none(), |panel| {
                panel.child(
                    div()
                        .text_color(p.danger)
                        .child("请输入 0 至 10240 之间的数字。"),
                )
            })
            .child(label("默认下载线程数"))
            .child(
                row()
                    .child(div().w(px(170.)).child(Input::new(&self.settings.threads)))
                    .child(
                        self.preference_button(
                            "threads-apply",
                            "应用默认线程数",
                            true,
                            threads.is_some_and(|threads| {
                                threads != self.prefs.default_download_threads
                            }),
                            cx,
                            move |app, _, cx| {
                                if let Some(threads) = threads {
                                    app.prefs.default_download_threads = threads;
                                    app.persist(cx);
                                }
                            },
                        ),
                    ),
            )
            .child(note("新下载未指定线程数时使用此值，不影响已有任务。", p))
            .when(threads.is_none(), |panel| {
                panel.child(div().text_color(p.danger).child(DOWNLOAD_THREADS_ERROR))
            })
    }

    fn render_layout(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let scale = self.settings.sliders[PreferenceSlider::Scale as usize]
            .read(cx)
            .value()
            .start()
            / 100.;
        card(p)
            .child(heading("界面与动效", p))
            .child(row().child(self.preference_switch(
                "reduced-motion",
                "减少动态效果",
                self.prefs.reduced_motion,
                cx,
                |app, checked| app.prefs.reduced_motion = checked,
            )))
            .child(note("减少过渡和循环动效；状态与进度仍实时更新。", p))
            .child(row().child(self.preference_switch(
                "compact-list",
                "紧凑列表",
                self.prefs.compact,
                cx,
                |app, checked| app.prefs.compact = checked,
            )))
            .child(note("缩小界面间距，适合小屏或任务较多时。", p))
            .child(self.render_preference_slider(PreferenceSlider::Scale, p, cx))
            .child(row().child(self.preference_button(
                "ui-scale-apply",
                "应用缩放",
                true,
                (scale - self.prefs.ui_scale).abs() > 0.001,
                cx,
                move |app, _, cx| {
                    app.prefs.ui_scale = scale;
                    app.persist(cx);
                },
            )))
            .child(row().child(self.preference_switch(
                "confirm-close",
                "有排队或进行中的任务时，退出前先确认",
                self.prefs.confirm_close,
                cx,
                |app, checked| app.prefs.confirm_close = checked,
            )))
            .child(row().child(self.preference_switch(
                "check-clipboard",
                "检查剪贴板中的 B 站链接",
                self.prefs.check_clipboard,
                cx,
                |app, checked| app.prefs.check_clipboard = checked,
            )))
            .child(note(
                "仅在窗口获得焦点时读取一次；识别到新链接时打开新建下载。",
                p,
            ))
            .child(row().child(self.preference_switch(
                "list-collapsed",
                "列表默认折叠",
                self.prefs.list_collapsed,
                cx,
                |app, checked| app.prefs.list_collapsed = checked,
            )))
            .child(note("记住每个剧集手动选择的展开或折叠状态。", p))
    }

    pub(super) fn render_about(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette();
        let status = self.updates.status();
        let can_check = self.updates.can_check();
        let text = match status {
            Status::Idle if !can_check => "当前会话不检查更新".into(),
            Status::Idle => "尚未检查更新".into(),
            Status::Checking => "正在检查更新…".into(),
            Status::UpToDate => "已是最新版本".into(),
            Status::NoCompatibleRelease => "更高版本暂无适用于当前平台的 GUI 包".into(),
            Status::Available(release) => format!("发现新版本 {}", release.tag),
            Status::Downloading(release) => format!("正在下载 {}…", release.tag),
            Status::Ready { version } => format!("v{version} 已安装，重启后生效"),
            Status::Error(error) => error.clone(),
        };
        let installable = update::restart_entry().is_ok();
        let control = match status {
            Status::Available(_) if installable => self.preference_button(
                "install-update",
                "下载并安装",
                true,
                true,
                cx,
                |app, _, _| app.updates.install(),
            ),
            Status::Ready { .. } => self.preference_button(
                "restart-update",
                "重启使用新版本",
                true,
                true,
                cx,
                |app, window, cx| app.restart_for_update(window, cx),
            ),
            _ => self.preference_button(
                "check-update",
                "检查更新",
                true,
                can_check && !status.is_checking(),
                cx,
                |app, _, _| app.updates.start(app.prefs.update_channel()),
            ),
        };
        let last = self.prefs.last_check;
        let last_check = if last == 0 {
            "从未检查".into()
        } else {
            let minutes = epoch().saturating_sub(last) / 60;
            match minutes {
                0 => "刚刚".into(),
                1..=59 => format!("{minutes} 分钟前"),
                60..=1439 => format!("{} 小时前", minutes / 60),
                _ => format!("{} 天前", minutes / 1440),
            }
        };
        let mut channels = row().child(label("更新通道"));
        for (index, (channel, text)) in [
            (UpdateChannel::Stable, "稳定版"),
            (UpdateChannel::Beta, "Beta"),
        ]
        .into_iter()
        .enumerate()
        {
            channels = channels.child(self.preference_button(
                ("update-channel", index),
                text,
                self.prefs.update_channel() == channel,
                !status.is_checking(),
                cx,
                move |app, _, cx| {
                    app.prefs.update.allow_pre_release = channel == UpdateChannel::Beta;
                    app.persist(cx);
                },
            ));
        }
        scroll(
            "about-scroll",
            stack()
                .child(
                    row()
                        .justify_between()
                        .child(heading("关于与更新", p))
                        .child(self.preference_button(
                            "back-to-settings",
                            "返回设置",
                            false,
                            true,
                            cx,
                            |app, _, cx| {
                                app.navigate(Page::Settings, cx);
                            },
                        )),
                )
                .child(
                    card(p)
                        .child(label(format!("BiliDL v{}", update::VERSION)))
                        .child(
                            div()
                                .text_color(if matches!(status, Status::Error(_)) {
                                    p.danger
                                } else {
                                    p.text
                                })
                                .child(text),
                        )
                        .child(row().child(control))
                        .child(note(format!("上次检查：{last_check}"), p))
                        .when(can_check && !installable, |view| {
                            view.child(note("此构建仅支持检查更新，不支持自动安装。", p))
                        }),
                )
                .child(
                    card(p)
                        .child(heading("更新设置", p))
                        .child(row().child(self.preference_switch(
                            "automatic-check",
                            "自动检查更新（每天最多一次）",
                            self.prefs.update.check_updates,
                            cx,
                            |app, checked| {
                                app.prefs.update.check_updates = checked;
                                if checked && app.updates.automatic_due() {
                                    app.updates.automatic(app.prefs.update_channel());
                                }
                            },
                        )))
                        .when(installable, |view| {
                            view.child(row().child(self.preference_switch(
                                "automatic-install",
                                "自动安装更新（重启应用后生效）",
                                self.prefs.update.auto_update,
                                cx,
                                |app, checked| app.prefs.update.auto_update = checked,
                            )))
                        })
                        .child(note("更新通道决定检查稳定版还是包含预发布的 Beta。", p))
                        .child(channels),
                )
                .child(
                    card(p)
                        .child(heading("项目与支持", p))
                        .child(
                            row()
                                .child(self.preference_button(
                                    "project-repo",
                                    "GitHub 仓库",
                                    false,
                                    true,
                                    cx,
                                    |_, _, cx| cx.open_url(update::REPO_URL),
                                ))
                                .child(self.preference_button(
                                    "project-issues",
                                    "反馈问题",
                                    false,
                                    true,
                                    cx,
                                    |_, _, cx| cx.open_url(update::ISSUES_URL),
                                )),
                        )
                        .child(note(format!("状态目录：{}", self.state_dir.display()), p)),
                ),
        )
    }

    fn request_account(
        &mut self,
        operation: Operation,
        action: AccountAction,
        cx: &mut Context<Self>,
    ) {
        self.request(operation, cx);
        if self.pending {
            self.settings.action = Some(action);
        }
    }

    pub(super) fn open_logout(&mut self, cx: &mut Context<Self>) {
        self.open_account(None, cx);
        self.settings.adding = false;
        self.settings.confirm_logout = self.auth.as_ref().is_some_and(|auth| auth.logged_in);
    }

    pub(super) fn render_accounts(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette();
        let target = self.account_for;
        let running = self.settings.action == Some(AccountAction::Login);
        let available = self.ready && !self.pending;
        let mut result = stack().child(
            row()
                .child(heading(
                    if target.is_some() {
                        "选择此任务的账号"
                    } else {
                        "账号与登录"
                    },
                    p,
                ))
                .child(self.preference_button(
                    "account-back",
                    "返回",
                    false,
                    !running,
                    cx,
                    |app, _, cx| {
                        app.settings.adding = false;
                        app.settings.confirm_logout = false;
                        app.return_from_accounts(cx);
                    },
                )),
        );
        if let Some(auth) = &self.auth {
            if let Some(notice) = &auth.notice {
                result = result.child(note(notice.clone(), p));
            }
            for (index, profile) in auth.profiles.iter().enumerate() {
                let active = auth.selected_profile.as_ref() == Some(&profile.id);
                let use_id = profile.id.clone();
                let forget_id = use_id.clone();
                let validity = match profile.validity {
                    ProfileValidity::Valid => "有效",
                    ProfileValidity::Expired => "已过期",
                    ProfileValidity::Unknown => "未验证",
                };
                let vip = match profile.account.vip {
                    Some(true) => "大会员",
                    Some(false) => "普通账号",
                    None => "会员状态未知",
                };
                let expiry = profile.expires_at.map_or_else(
                    || "登录有效期：站点未提供".to_owned(),
                    |time| {
                        let left = (time / 1000).saturating_sub(epoch());
                        if left == 0 {
                            "登录凭据已过期".into()
                        } else {
                            format!("距登录凭据到期还有 {} 小时", left.div_ceil(3600))
                        }
                    },
                );
                let mut actions = row().child(self.preference_button(
                    ("profile-use", index),
                    if target.is_some() {
                        "使用并重试"
                    } else if active {
                        "当前账号"
                    } else {
                        "使用"
                    },
                    target.is_some(),
                    available && (target.is_some() || !active),
                    cx,
                    move |app, _, cx| {
                        if let Some(id) = target {
                            app.request(
                                Operation::RetargetProfile {
                                    id,
                                    profile: Some(use_id.clone()),
                                },
                                cx,
                            );
                        } else {
                            app.request_account(
                                Operation::SelectProfile(use_id.clone()),
                                AccountAction::Select,
                                cx,
                            );
                        }
                    },
                ));
                if target.is_none() {
                    actions = actions.child(self.preference_button(
                        ("profile-forget", index),
                        "移除凭据",
                        false,
                        available,
                        cx,
                        move |app, _, cx| {
                            app.request(Operation::ForgetProfile(forget_id.clone()), cx)
                        },
                    ));
                }
                result = result.child(
                    card(p)
                        .child(label(profile.account.name.clone()))
                        .child(note(
                            format!(
                                "{vip} · {validity} · {}",
                                if profile.remembered {
                                    "已记住"
                                } else {
                                    "仅本次会话"
                                }
                            ),
                            p,
                        ))
                        .child(note(expiry, p))
                        .child(actions),
                );
            }
        }
        let logged_in = self.auth.as_ref().is_some_and(|auth| auth.logged_in);
        if self
            .auth
            .as_ref()
            .is_none_or(|auth| auth.profiles.is_empty())
        {
            result = result.child(note("没有可选的登录凭据。", p));
        }
        if logged_in && target.is_none() && !self.settings.adding && !running {
            let mut actions = row()
                .child(self.preference_button(
                    "add-account",
                    "添加账号",
                    true,
                    available,
                    cx,
                    |app, _, _| {
                        app.settings.adding = true;
                        app.settings.remember = false;
                        app.settings.confirm_logout = false;
                    },
                ))
                .child(self.preference_button(
                    "anonymous-account",
                    "使用访客",
                    false,
                    available,
                    cx,
                    |app, _, cx| {
                        app.request_account(Operation::Anonymous, AccountAction::Select, cx)
                    },
                ));
            if self.settings.confirm_logout {
                actions = actions
                    .child(self.preference_button(
                        "confirm-logout",
                        "确认退出",
                        false,
                        available,
                        cx,
                        |app, _, cx| {
                            app.settings.confirm_logout = false;
                            app.request_account(Operation::Logout, AccountAction::Logout, cx);
                        },
                    ))
                    .child(self.preference_button(
                        "cancel-logout",
                        "取消",
                        false,
                        true,
                        cx,
                        |app, _, _| app.settings.confirm_logout = false,
                    ));
            } else {
                actions = actions.child(
                    self.preference_button(
                        "logout",
                        "退出登录",
                        false,
                        available,
                        cx,
                        |app, _, _| app.settings.confirm_logout = true,
                    )
                    .flex_row_reverse()
                    .gap_2()
                    .child(crate::icons::glyph(
                        "icons/log-out.svg",
                        if available { p.text } else { p.muted },
                    )),
                );
            }
            return scroll(
                "accounts-scroll",
                result.child(
                    card(p)
                        .child(note(
                            if self.settings.confirm_logout {
                                "退出后需要重新扫码，确定退出吗？"
                            } else if self.prefs.remember_login {
                                "当前保持登录。凭据只保存在系统凭据库。"
                            } else {
                                "当前仅本次会话登录。"
                            },
                            p,
                        ))
                        .child(actions),
                ),
            );
        }
        let mut login = card(p)
            .child(heading(
                if self.settings.adding || target.is_some() {
                    "添加账号"
                } else {
                    "扫码登录"
                },
                p,
            ))
            .child(note("使用哔哩哔哩手机客户端扫码。", p));
        if running {
            let left = self
                .settings
                .deadline
                .map(|time| time.saturating_duration_since(Instant::now()));
            let expired = left.is_some_and(|time| time.is_zero())
                || self.settings.qr_status == Some(QrStatus::Expired);
            let status = if self.settings.cancelling {
                "正在取消，请等待当前请求结束…"
            } else if expired {
                "二维码已过期，正在结束会话…"
            } else if self.settings.qr_status == Some(QrStatus::WaitingForConfirmation) {
                "已扫码，请在手机上确认"
            } else if self.settings.qr.is_some() {
                "等待扫码"
            } else {
                "正在获取二维码…"
            };
            if let Some(qr) = self
                .settings
                .qr
                .as_ref()
                .filter(|_| !expired && !self.settings.cancelling)
            {
                login = login.child(
                    img(qr.clone())
                        .size(px(232.))
                        .object_fit(ObjectFit::Contain),
                );
            }
            login = login.child(label(status));
            if let Some(left) = left.filter(|_| !self.settings.cancelling) {
                login = login.child(note(format!("有效期剩余 {} 秒", left.as_secs()), p));
            }
            login = login.child(row().child(self.preference_button(
                "login-cancel",
                "取消登录",
                false,
                !self.settings.cancelling,
                cx,
                |app, _, cx| {
                    app.settings.cancelling = true;
                    app.settings.clear_qr();
                    app.cancel(cx);
                },
            )));
        } else {
            let persistent = self.prefs.storage_path.is_none() || self.prefs.persistent_login;
            let remembered = self.settings.remember && persistent;
            login = login
                .child(
                    row()
                        .child(self.preference_button(
                            "login-once",
                            "仅本次登录",
                            !remembered,
                            available,
                            cx,
                            |app, _, _| app.settings.remember = false,
                        ))
                        .child(self.preference_button(
                            "login-remember",
                            "保持登录状态",
                            remembered,
                            available && persistent,
                            cx,
                            |app, _, _| app.settings.remember = true,
                        )),
                )
                .child(note(
                    if !persistent {
                        "当前隔离配置不能使用系统凭据库。"
                    } else if remembered {
                        "凭据保存在系统凭据库，下次启动可自动恢复。"
                    } else {
                        "凭据仅保留在内存中，关闭应用即清除。"
                    },
                    p,
                ));
            let activate = target.is_none() && !self.settings.adding;
            let mut actions = row().child(self.preference_button(
                "login-start",
                "获取登录二维码",
                true,
                available,
                cx,
                move |app, _, cx| {
                    app.settings.clear_qr();
                    app.request_account(
                        Operation::Login {
                            remember: remembered,
                            activate,
                        },
                        AccountAction::Login,
                        cx,
                    );
                },
            ));
            if self.settings.adding {
                actions = actions.child(self.preference_button(
                    "add-cancel",
                    "取消添加",
                    false,
                    true,
                    cx,
                    |app, _, _| app.settings.adding = false,
                ));
            }
            if self.prefs.remember_login && !logged_in && !self.settings.adding && target.is_none()
            {
                actions = actions.child(self.preference_button(
                    "login-restore",
                    "恢复保存的登录",
                    false,
                    available,
                    cx,
                    |app, _, cx| {
                        app.request_account(Operation::RestoreSession, AccountAction::Restore, cx)
                    },
                ));
            }
            if logged_in && target.is_some() {
                login = login.child(note("添加账号不会改变全局账号。", p));
            }
            login = login.child(actions).child(note(
                "点击获取后才连接登录服务；登录成功前不会改变当前账号。",
                p,
            ));
        }
        scroll("accounts-scroll", result.child(login))
    }

    pub(super) fn preferences_login(
        &mut self,
        snapshot: AuthSnapshot,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings.action != Some(AccountAction::Login) || self.settings.cancelling {
            return;
        }
        self.settings.qr_status = snapshot.qr_status;
        if let Some(challenge) = snapshot.qr {
            self.settings.qr = make_qr(&challenge.login_url);
            if self.settings.qr.is_none() {
                self.error = Some("无法生成二维码，请取消后重试。".into());
            }
            let deadline = Instant::now() + Duration::from_secs(challenge.expires_in_secs);
            self.settings.deadline = Some(deadline);
            let executor = cx.background_executor().clone();
            cx.spawn(async move |app, cx| {
                while Instant::now() < deadline {
                    executor.timer(Duration::from_secs(1)).await;
                    if !app
                        .update(cx, |app, cx| {
                            if app.settings.deadline != Some(deadline) {
                                return false;
                            }
                            if Instant::now() >= deadline {
                                app.settings.qr = None;
                            }
                            cx.notify();
                            true
                        })
                        .unwrap_or(false)
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        cx.notify();
    }

    pub(super) fn preferences_operation_failed(&mut self, cx: &mut Context<Self>) {
        if self.settings.action.take() == Some(AccountAction::Login) {
            self.settings.clear_qr();
            self.settings.cancelling = false;
        }
        cx.notify();
    }

    fn set_default_output(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let previous = self.prefs.output.replace(path.clone());
        if let Err(error) = self.prefs.save_checked() {
            self.prefs.output = previous;
            self.error = Some(format!(
                "无法保存默认下载目录，仍使用原目录。{}",
                backend::error_message(&error)
            ));
            cx.notify();
            return;
        }
        self.settings.output.update(cx, |input, cx| {
            input.set_value(path.display().to_string(), window, cx)
        });
        self.output = path;
        cx.notify();
    }

    /// Persist `path` as the default for one content category, keyed by the
    /// `SearchCategory` serde name. Falls back to nothing when `category` is
    /// `All`: "all" is not a category the user can set a default for.
    pub(super) fn set_category_output(
        &mut self,
        category: SearchCategory,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if category == SearchCategory::All {
            return;
        }
        let key = serde_json::to_value(category)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned));
        if let Some(key) = key {
            self.prefs.category_output.insert(key, path);
            self.persist(cx);
        }
    }

    /// The stored default for `category`, if the user set one.
    pub(super) fn category_output(&self, category: SearchCategory) -> Option<&Path> {
        let key = serde_json::to_value(category)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))?;
        self.prefs.category_output.get(&key).map(PathBuf::as_path)
    }

    pub(super) fn preferences_outcome(
        &mut self,
        outcome: Outcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Outcome> {
        match outcome {
            Outcome::Output(path) => self.set_default_output(path, window, cx),
            Outcome::LocationFailed { path, error } => self.report_location_failure(&path, &error),
            Outcome::Auth(mut snapshot) => {
                snapshot.qr = None;
                snapshot.qr_status = None;
                let action = self.settings.action.take();
                if action == Some(AccountAction::Login) {
                    self.settings.clear_qr();
                    self.settings.cancelling = false;
                }
                let remembered = snapshot.selected_profile.as_ref().is_some_and(|id| {
                    snapshot
                        .profiles
                        .iter()
                        .any(|profile| profile.id == *id && profile.remembered)
                });
                if self.prefs.remember_login != remembered {
                    self.prefs.remember_login = remembered;
                    self.persist(cx);
                }
                let logged_in = snapshot.logged_in;
                self.auth = Some(snapshot);
                if action == Some(AccountAction::Select)
                    || (action == Some(AccountAction::Login) && logged_in)
                {
                    self.settings.adding = false;
                    if matches!(self.page, super::Page::Account) {
                        self.return_from_accounts(cx);
                    }
                }
            }
            Outcome::ProfileAdded {
                mut auth,
                profile_id,
            } => {
                auth.qr = None;
                auth.qr_status = None;
                self.auth = Some(auth);
                self.settings.action = None;
                self.settings.adding = false;
                self.settings.cancelling = false;
                self.settings.clear_qr();
                if let Some(id) = self.account_for {
                    self.request(
                        Operation::RetargetProfile {
                            id,
                            profile: Some(profile_id),
                        },
                        cx,
                    );
                } else if matches!(self.page, super::Page::Account) {
                    self.return_from_accounts(cx);
                }
            }
            outcome => return Some(outcome),
        }
        cx.notify();
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_drag_corners_bounds_and_body() {
        let initial = [0.25, 0.25, 0.5, 0.5];
        let check = |actual: [f32; 4], expected: [f32; 4]| {
            for (actual, expected) in actual.into_iter().zip(expected) {
                assert!(
                    (actual - expected).abs() < 0.000_01,
                    "{actual} != {expected}"
                );
            }
        };
        for (right, bottom, expected) in [
            (false, false, [0.375, 0.125, 0.375, 0.625]),
            (true, false, [0.25, 0.125, 0.625, 0.625]),
            (false, true, [0.375, 0.25, 0.375, 0.375]),
            (true, true, [0.25, 0.25, 0.625, 0.375]),
        ] {
            let drag = CropDrag {
                initial,
                part: CropPart::Corner { right, bottom },
            };
            check(drag.adjusted(0.125, -0.125), expected);
            let dx = if right { 2. } else { -2. };
            let dy = if bottom { 2. } else { -2. };
            check(
                drag.adjusted(dx, dy),
                [
                    if right { 0.25 } else { 0. },
                    if bottom { 0.25 } else { 0. },
                    0.75,
                    0.75,
                ],
            );
            check(
                drag.adjusted(-dx, -dy),
                [
                    if right { 0.25 } else { 0.75 - MIN_CROP },
                    if bottom { 0.25 } else { 0.75 - MIN_CROP },
                    MIN_CROP,
                    MIN_CROP,
                ],
            );
        }
        let body = CropDrag {
            initial,
            part: CropPart::Body,
        };
        check(body.adjusted(0.125, -0.125), [0.375, 0.125, 0.5, 0.5]);
        check(body.adjusted(2., -2.), [0.5, 0., 0.5, 0.5]);
        check(body.adjusted(-2., 2.), [0., 0.5, 0.5, 0.5]);
    }
}
