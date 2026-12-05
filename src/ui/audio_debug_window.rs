use std::time::Duration;

use anyhow::Result;
use gpui::{
    App, AppContext, BorrowAppContext, Bounds, Context, Global, IntoElement, MouseButton, Render,
    Subscription, Task, Timer, Window, WindowBounds, WindowHandle, WindowOptions, div, prelude::*,
    px, rgb, size,
};
use yinqidao_audio_spatial::{
    ChannelLayout, SpatialDebugReflectionWall, SpatialDebugSnapshot, SpatialDebugSourceKind,
    SpeakerLayout, late_field_telemetry, pinna_cue_telemetry,
};

use crate::audio::{
    AudioDebugMonitorMode, AudioDebugSnapshot, HeadTrackingBridge, HeadTrackingEulerPose,
    ManualHeadTrackingProvider, Vec3, audio_debug_latest_snapshot, reset_runtime_listener_pose,
    set_audio_debug_enabled, set_audio_debug_monitor_mode, spatial_debug_latest_snapshot,
};
use crate::ui::theme::{
    ACCENT_RED, STAGE_BG, STAGE_BG_ELEVATED, STAGE_BG_SUNKEN, SUCCESS_GREEN, text_secondary,
    text_tertiary, WARNING_AMBER, dark, success_fg,
};

use super::{
    audio_debug_analysis::{analysis_sections, stage_card as analysis_stage_card},
    audio_spatial_debug_3d::{SpatialDebug3dCamera, SpatialDebug3dScene},
};

const DEBUG_UI_TICK: Duration = Duration::from_millis(33);
const SOURCE_ROWS: usize = 12;
const REFLECTION_ROWS: usize = 24;
const CAMERA_ORBIT_RADIANS_PER_PIXEL: f32 = 0.0075;
const HEAD_TRACK_RADIANS_PER_PIXEL: f32 = 0.0065;

#[derive(Default)]
struct AudioDebugWindowState {
    window: Option<WindowHandle<AudioDebugView>>,
}

impl Global for AudioDebugWindowState {}

pub(crate) fn open(cx: &mut App) -> Result<()> {
    ensure_window_state(cx);
    if let Some(existing) = cx
        .try_global::<AudioDebugWindowState>()
        .and_then(|state| state.window.clone())
    {
        if existing
            .update(cx, |view, window, view_cx| {
                window.show_window();
                view.ensure_refresh_task(view_cx);
            })
            .is_ok()
        {
            set_audio_debug_enabled(true);
            return Ok(());
        }
        cx.update_global(|state: &mut AudioDebugWindowState, _cx| state.window = None);
    }

    remove_untracked_windows(cx);
    set_audio_debug_enabled(true);
    let bounds = Bounds::centered(None, size(px(1_440.0), px(960.0)), cx);
    let window = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(1_080.0), px(720.0))),
            is_resizable: true,
            is_minimizable: true,
            is_movable: true,
            ..Default::default()
        },
        |_, cx| cx.new(AudioDebugView::new),
    )?;
    cx.update_global(|state: &mut AudioDebugWindowState, _cx| {
        state.window = Some(window);
    });
    Ok(())
}

pub(crate) fn shutdown(cx: &mut App) {
    ensure_window_state(cx);
    set_audio_debug_enabled(false);
    reset_runtime_listener_pose();
    let tracked = cx.update_global(|state: &mut AudioDebugWindowState, _cx| state.window.take());
    if let Some(window) = tracked {
        let _ = window.update(cx, |_view, window, _cx| window.remove_window());
    }
    remove_untracked_windows(cx);
}

fn ensure_window_state(cx: &mut App) {
    if !cx.has_global::<AudioDebugWindowState>() {
        cx.set_global(AudioDebugWindowState::default());
    }
}

fn remove_untracked_windows(cx: &mut App) {
    let windows: Vec<_> = cx
        .windows()
        .into_iter()
        .filter_map(|window| window.downcast::<AudioDebugView>())
        .collect();
    for window in windows {
        let _ = window.update(cx, |_view, window, _cx| window.remove_window());
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AudioDebugTab {
    #[default]
    Overview,
    Telemetry,
    Reflection,
    Analysis,
}

impl AudioDebugTab {
    fn label(self) -> &'static str {
        match self {
            Self::Overview => crate::i18n::text("ui-overview-3d-7c226f", "概览 · 3D"),
            Self::Telemetry => crate::i18n::text("ui-spatial-telemetry-4ec291","空间遥测"),
            Self::Reflection => crate::i18n::text("ui-reflection-matrix-071e50","反射矩阵"),
            Self::Analysis => crate::i18n::text("ui-signal-analysis-4ffaf3","信号分析"),
        }
    }
}

pub(crate) struct AudioDebugView {
    snapshot: AudioDebugSnapshot,
    spatial_snapshot: Option<SpatialDebugSnapshot>,
    gpu_scene: SpatialDebug3dScene,
    camera: SpatialDebug3dCamera,
    drag_anchor: Option<(f32, f32)>,
    head_tracking: HeadTrackingBridge<ManualHeadTrackingProvider>,
    head_tracking_demo: bool,
    head_yaw: f32,
    head_pitch: f32,
    tab: AudioDebugTab,
    frozen: bool,
    refresh_task: Option<Task<()>>,
    _release_subscription: Subscription,
}

impl AudioDebugView {
    fn new(cx: &mut Context<Self>) -> Self {
        let snapshot = audio_debug_latest_snapshot();
        let spatial_snapshot = spatial_debug_latest_snapshot();
        let mut gpu_scene = SpatialDebug3dScene::default();
        gpu_scene.update(spatial_snapshot);
        let release_subscription = cx.on_release(|_, cx| {
            set_audio_debug_enabled(false);
            reset_runtime_listener_pose();
            if cx.has_global::<AudioDebugWindowState>() {
                cx.update_global(|state: &mut AudioDebugWindowState, _cx| {
                    state.window = None;
                });
            }
        });
        Self {
            snapshot,
            spatial_snapshot,
            gpu_scene,
            camera: SpatialDebug3dCamera::default(),
            drag_anchor: None,
            head_tracking: HeadTrackingBridge::new(ManualHeadTrackingProvider::default()),
            head_tracking_demo: false,
            head_yaw: 0.0,
            head_pitch: 0.0,
            tab: AudioDebugTab::default(),
            frozen: false,
            refresh_task: None,
            _release_subscription: release_subscription,
        }
    }

    fn ensure_refresh_task(&mut self, cx: &mut Context<Self>) {
        if self.frozen || self.refresh_task.is_some() {
            return;
        }
        self.refresh_task = Some(cx.spawn(async move |this, cx| {
            loop {
                Timer::after(DEBUG_UI_TICK).await;
                let keep_running = match this.update(cx, |view, cx| {
                    if view.frozen {
                        return false;
                    }
                    let audio = audio_debug_latest_snapshot();
                    let spatial = spatial_debug_latest_snapshot();
                    let audio_changed = audio.sequence != view.snapshot.sequence;
                    let spatial_changed = spatial.as_ref().map(|snapshot| snapshot.sequence)
                        != view
                            .spatial_snapshot
                            .as_ref()
                            .map(|snapshot| snapshot.sequence);
                    if spatial_changed {
                        view.gpu_scene.update(spatial);
                        view.spatial_snapshot = spatial;
                    }
                    if audio_changed {
                        view.snapshot = audio;
                    }
                    if audio_changed || spatial_changed {
                        cx.notify();
                    }
                    true
                }) {
                    Ok(keep_running) => keep_running,
                    Err(_) => break,
                };
                if !keep_running {
                    break;
                }
            }
        }));
    }

    fn publish_debug_head_pose(&mut self) {
        self.head_tracking
            .provider_mut()
            .push_euler(HeadTrackingEulerPose {
                position_meters: Vec3::ZERO,
                yaw_radians: self.head_yaw,
                pitch_radians: self.head_pitch,
                roll_radians: 0.0,
            });
        let _ = self.head_tracking.poll_and_publish();
    }

    fn center_debug_head_pose(&mut self) {
        self.head_yaw = 0.0;
        self.head_pitch = 0.0;
        self.head_tracking.reset();
        if self.head_tracking_demo {
            self.publish_debug_head_pose();
        }
    }
}

impl Render for AudioDebugView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        super::enable_inactive_window_animations(window);
        self.ensure_refresh_task(cx);
        let snapshot = self.snapshot.clone();
        let spatial = self.spatial_snapshot;
        let frozen = self.frozen;
        let head_tracking_demo = self.head_tracking_demo;
        let tab = self.tab;
        let interaction_hint = if head_tracking_demo {
            "HEAD TRACK 开启 · 拖拽=实时听者转头 · 滚轮=Zoom · 双击=听者归中"
        } else {
            "球面网格=直达 Source Field · 彩色 bounce=次级 Room Early · 蓝=左耳路径 · 红=右耳路径 · 拖拽 Orbit · 滚轮 Zoom · 双击 Reset"
        };

        let content = match tab {
            AudioDebugTab::Overview => {
                let scene_view = self.gpu_scene.view(self.camera);
                let mesh_error = self.gpu_scene.error();
                overview_tab(
                    &snapshot,
                    spatial,
                    scene_view,
                    mesh_error,
                    interaction_hint,
                    cx,
                )
            }
            AudioDebugTab::Telemetry => telemetry_tab(spatial),
            AudioDebugTab::Reflection => reflection_tab(spatial),
            AudioDebugTab::Analysis => analysis_tab(&snapshot),
        };

        div()
            .id("audio-debug-root")
            .size_full()
            .overflow_hidden()
            .bg(STAGE_BG_SUNKEN)
            .text_color(dark::text_primary())
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .px_5()
                    .pt_4()
                    .pb_3()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .truncate()
                                    .child("Audio Laboratory"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(text_secondary())
                                    .truncate()
                                    .child(format!(
                                        "SOURCE / EQ / SPATIAL · {} Hz · frame #{} · 监听 {} · scene {} · bed {}",
                                        snapshot.sample_rate,
                                        snapshot.sequence,
                                        snapshot.monitor_mode.label(),
                                        spatial.map_or(0, |scene| scene.sequence),
                                        spatial.map_or("--", |scene| layout_name(scene.layout)),
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(monitor_button("A SOURCE", snapshot.monitor_mode == AudioDebugMonitorMode::Source)
                                .on_click(cx.listener(|_, _, _, _| set_audio_debug_monitor_mode(AudioDebugMonitorMode::Source))))
                            .child(monitor_button("B POST-EQ", snapshot.monitor_mode == AudioDebugMonitorMode::PostEq)
                                .on_click(cx.listener(|_, _, _, _| set_audio_debug_monitor_mode(AudioDebugMonitorMode::PostEq))))
                            .child(monitor_button("C SPATIAL", snapshot.monitor_mode == AudioDebugMonitorMode::PostSpatial)
                                .on_click(cx.listener(|_, _, _, _| set_audio_debug_monitor_mode(AudioDebugMonitorMode::PostSpatial))))
                            .child(monitor_button("HEAD TRACK", head_tracking_demo).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.head_tracking_demo = !this.head_tracking_demo;
                                    this.drag_anchor = None;
                                    if this.head_tracking_demo {
                                        this.publish_debug_head_pose();
                                    } else {
                                        this.center_debug_head_pose();
                                    }
                                    cx.notify();
                                }),
                            ))
                            .child(action_button(crate::i18n::text("ui-reset-view-d26785", "重置视角")).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.camera.reset();
                                    this.drag_anchor = None;
                                    cx.notify();
                                }),
                            ))
                            .child(action_button(crate::i18n::text("ui-recenter-listener-afb656", "听者归中")).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.center_debug_head_pose();
                                    this.drag_anchor = None;
                                    cx.notify();
                                }),
                            ))
                            .child(action_button(if frozen { crate::i18n::text("ui-resume-sampling-db31c1", "继续采样") } else { crate::i18n::text("ui-freeze-analyzer-39ca27", "冻结分析") }).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.frozen = !this.frozen;
                                    if this.frozen {
                                        this.refresh_task = None;
                                    } else {
                                        this.ensure_refresh_task(cx);
                                    }
                                    cx.notify();
                                }),
                            )),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .px_5()
                    .pb_3()
                    .child(debug_tab_bar(tab, cx)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .px_5()
                    .pb_5()
                    .child(content),
            )
    }
}

fn debug_tab_bar(active: AudioDebugTab, cx: &mut Context<AudioDebugView>) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(debug_tab_button(AudioDebugTab::Overview, active, cx))
        .child(debug_tab_button(AudioDebugTab::Telemetry, active, cx))
        .child(debug_tab_button(AudioDebugTab::Reflection, active, cx))
        .child(debug_tab_button(AudioDebugTab::Analysis, active, cx))
}

fn debug_tab_button(
    tab: AudioDebugTab,
    active: AudioDebugTab,
    cx: &mut Context<AudioDebugView>,
) -> impl IntoElement {
    let is_active = tab == active;
    div()
        .id(tab.label())
        .px_3()
        .py_1p5()
        .rounded_lg()
        .cursor_pointer()
        .border_1()
        .border_color(if is_active {
            gpui::Hsla::from(ACCENT_RED)
        } else {
            dark::border()
        })
        .bg(if is_active {
            dark::white(0.10)
        } else {
            gpui::Hsla::from(STAGE_BG_ELEVATED)
        })
        .text_xs()
        .font_weight(if is_active {
            gpui::FontWeight::SEMIBOLD
        } else {
            gpui::FontWeight::MEDIUM
        })
        .text_color(if is_active {
            gpui::Hsla::from(ACCENT_RED)
        } else {
            gpui::Hsla::from(text_secondary())
        })
        .hover(|style| style.bg(dark::hover_fill()))
        .on_click(cx.listener(move |this, _, _, cx| {
            if this.tab != tab {
                this.tab = tab;
                cx.notify();
            }
        }))
        .child(tab.label())
}

fn overview_tab(
    snapshot: &AudioDebugSnapshot,
    spatial: Option<SpatialDebugSnapshot>,
    scene_view: Option<std::sync::Arc<gpui_3d::SceneView>>,
    mesh_error: Option<std::sync::Arc<str>>,
    interaction_hint: &'static str,
    cx: &mut Context<AudioDebugView>,
) -> gpui::AnyElement {
    let subtitle = spatial.map_or_else(
        || crate::i18n::text("ui-waiting-for-spatial-audio-e8f742", "等待 SpatialEngine scene").to_string(),
        |scene| {
            format!(
                "{} · {} source · {} early reflection · {} Hz · seq {} · speaker 亮度/大小=实时 RMS+Peak · 独立 L/R ear path",
                layout_name(scene.layout),
                scene.source_count,
                scene.reflection_count,
                scene.sample_rate,
                scene.sequence,
            )
        },
    );
    div()
        .size_full()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex_none()
                .flex()
                .gap_3()
                .child(analysis_stage_card(
                    "SOURCE",
                    crate::i18n::text("ui-decoding-binaural-rendering-resampling-eb9396", "解码 / 多声道双耳化 / 重采样"),
                    &snapshot.source,
                    text_secondary().into(),
                ))
                .child(analysis_stage_card(
                    "POST-EQ",
                    crate::i18n::text("ui-10-band-peq-preamp-233bae", "十段 PEQ + Preamp"),
                    &snapshot.eq,
                    rgb(0xffa63d).into(),
                ))
                .child(analysis_stage_card(
                    "POST-SPATIAL",
                    "球形 Source Bed / Pinna / 次级 Early / FDN Late",
                    &snapshot.spatial,
                    rgb(0x56d38f).into(),
                )),
        )
        .child(
            panel(
                "Spherical Spatial Field · GPU 3D",
                Some(subtitle),
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(environment_metrics(spatial))
                    .child(spatial_field_canvas(
                        scene_view,
                        mesh_error,
                        interaction_hint,
                        cx,
                    )),
            )
            .flex_1()
            .min_h(px(0.0)),
        )
        .into_any_element()
}

fn spatial_field_canvas(
    scene_view: Option<std::sync::Arc<gpui_3d::SceneView>>,
    mesh_error: Option<std::sync::Arc<str>>,
    interaction_hint: &'static str,
    cx: &mut Context<AudioDebugView>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id("spatial-sphere-3d-interaction")
        .relative()
        .w_full()
        .flex_1()
        .min_h(px(200.0))
        .overflow_hidden()
        .rounded_lg()
        .bg(STAGE_BG_SUNKEN)
        .child(match scene_view {
            Some(scene) => div()
                .absolute()
                .inset_0()
                .child(gpui_3d::scene_view::element(scene))
                .into_any_element(),
            None => div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(text_secondary())
                .child(mesh_error.map_or_else(
                    || crate::i18n::text("ui-play-spatial-audio-to-see-the-3d-sound-field-f7afce", "播放空间音频后显示球形 3D 声场").to_string(),
                    |error| format!("3D shader/mesh: {error}"),
                ))
                .into_any_element(),
        })
        .child(
            div()
                .absolute()
                .bottom_2()
                .left_2()
                .px_2()
                .py_1()
                .rounded_md()
                .bg(STAGE_BG)
                .text_xs()
                .text_color(text_secondary())
                .child(interaction_hint),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, event: &gpui::MouseDownEvent, _window, cx| {
                cx.stop_propagation();
                if event.click_count >= 2 {
                    if this.head_tracking_demo {
                        this.center_debug_head_pose();
                    } else {
                        this.camera.reset();
                    }
                    this.drag_anchor = None;
                    cx.notify();
                    return;
                }
                this.drag_anchor = Some((f32::from(event.position.x), f32::from(event.position.y)));
            }),
        )
        .on_mouse_move(
            cx.listener(|this, event: &gpui::MouseMoveEvent, _window, cx| {
                if !event.dragging() {
                    return;
                }
                let current = (f32::from(event.position.x), f32::from(event.position.y));
                let Some(previous) = this.drag_anchor else {
                    this.drag_anchor = Some(current);
                    return;
                };
                let dx = current.0 - previous.0;
                let dy = current.1 - previous.1;
                if dx.abs() > f32::EPSILON || dy.abs() > f32::EPSILON {
                    if this.head_tracking_demo {
                        this.head_yaw = (this.head_yaw - dx * HEAD_TRACK_RADIANS_PER_PIXEL)
                            .rem_euclid(std::f32::consts::PI * 2.0);
                        this.head_pitch = (this.head_pitch - dy * HEAD_TRACK_RADIANS_PER_PIXEL)
                            .clamp(-1.35, 1.35);
                        this.publish_debug_head_pose();
                    } else {
                        this.camera.orbit(
                            -dx * CAMERA_ORBIT_RADIANS_PER_PIXEL,
                            dy * CAMERA_ORBIT_RADIANS_PER_PIXEL,
                        );
                    }
                    this.drag_anchor = Some(current);
                    cx.notify();
                }
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, _, _, _| this.drag_anchor = None),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|this, _, _, _| this.drag_anchor = None),
        )
        .on_scroll_wheel(
            cx.listener(|this, event: &gpui::ScrollWheelEvent, _window, cx| {
                cx.stop_propagation();
                let delta = event.delta.pixel_delta(px(48.0)).y;
                if delta < px(0.0) {
                    this.camera.zoom_by(1.10);
                } else if delta > px(0.0) {
                    this.camera.zoom_by(0.91);
                } else {
                    return;
                }
                cx.notify();
            }),
        )
}

fn telemetry_tab(spatial: Option<SpatialDebugSnapshot>) -> gpui::AnyElement {
    div()
        .size_full()
        .child(
            panel(
                "Spatial Telemetry",
                Some("exact source-bed layout / Peak+RMS / ITD / ILD / pinna / late field".into()),
                div()
                    .id("audio-debug-telemetry-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(environment_metrics(spatial))
                            .child(source_telemetry_grid(spatial)),
                    ),
            )
            .size_full(),
        )
        .into_any_element()
}

fn reflection_tab(spatial: Option<SpatialDebugSnapshot>) -> gpui::AnyElement {
    div()
        .size_full()
        .child(
            panel(
                "Image-source Early Reflection Matrix",
                Some("secondary room acoustics · source → floor/ceiling/wall bounce → left/right ear · excess delay / binaural arrival".into()),
                div()
                    .id("audio-debug-reflection-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .child(reflection_telemetry_grid(spatial)),
            )
            .size_full(),
        )
        .into_any_element()
}

fn analysis_tab(snapshot: &AudioDebugSnapshot) -> gpui::AnyElement {
    div()
        .id("audio-debug-analysis-scroll")
        .size_full()
        .overflow_y_scroll()
        .child(analysis_sections(snapshot.clone()))
        .into_any_element()
}

fn monitor_button(label: &'static str, active: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(label)
        .px_3()
        .py_2()
        .rounded_lg()
        .cursor_pointer()
        .border_1()
        .border_color(if active {
            SUCCESS_GREEN.into()
        } else {
            dark::border()
        })
        .bg(if active {
            success_fg()
        } else {
            STAGE_BG_ELEVATED.into()
        })
        .text_xs()
        .child(label)
}

fn action_button(label: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(label)
        .px_2()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .border_1()
        .border_color(dark::border())
        .bg(STAGE_BG_ELEVATED)
        .text_xs()
        .child(label)
}

fn panel(title: &'static str, subtitle: Option<String>, content: impl IntoElement) -> gpui::Div {
    let mut header = div().flex().flex_col().gap_0p5().child(
        div()
            .text_sm()
            .font_weight(gpui::FontWeight::BOLD)
            .child(title),
    );
    if let Some(subtitle) = subtitle {
        header = header.child(div().text_xs().text_color(text_secondary()).child(subtitle));
    }
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_3()
        .rounded_xl()
        .border_1()
        .border_color(dark::border())
        .bg(STAGE_BG_ELEVATED)
        .child(header)
        .child(content)
}

fn metric(label: &'static str, value: String) -> gpui::Div {
    div()
        .px_2()
        .py_1()
        .rounded_md()
        .bg(STAGE_BG_SUNKEN)
        .border_1()
        .border_color(dark::border())
        .flex()
        .flex_col()
        .gap_0p5()
        .flex_grow()
        .flex_basis(px(84.0))
        .child(div().text_xs().text_color(text_tertiary()).child(label))
        .child(div().text_xs().child(value))
}

fn environment_metrics(spatial: Option<SpatialDebugSnapshot>) -> gpui::AnyElement {
    let Some(snapshot) = spatial else {
        return div()
            .text_xs()
            .text_color(text_secondary())
            .child(crate::i18n::text("ui-waiting-for-scene-74435a", "等待 scene"))
            .into_any_element();
    };
    let late = late_field_telemetry(snapshot.sample_rate, snapshot.environment);
    div()
        .flex()
        .items_center()
        .gap_2()
        .flex_wrap()
        .child(metric("Bed", layout_name(snapshot.layout).to_string()))
        .child(metric("Sources", snapshot.source_count.to_string()))
        .child(metric(
            "Room",
            format!("{:.0}%", snapshot.environment.room_size * 100.0),
        ))
        .child(metric(
            "Early Wet",
            format!("{:.0}%", snapshot.environment.mix * 100.0),
        ))
        .child(metric(
            "Damp",
            format!("{:.0}%", snapshot.environment.damping * 100.0),
        ))
        .child(metric("FDN Wet", format!("{:.1}%", late.wet_gain * 100.0)))
        .child(metric("Feedback", format!("{:.3}", late.feedback_gain)))
        .child(metric(
            "Cutoff",
            format!("{:.0} Hz", late.damping_cutoff_hz),
        ))
        .child(metric(
            "Late Delay",
            format!(
                "{:.1}–{:.1} ms",
                late.minimum_delay_ms, late.maximum_delay_ms
            ),
        ))
        .into_any_element()
}

/// One card per active source in a wrapping grid. A 400px basis gives two
/// columns at the minimum window size and grows to three or four on wider
/// screens instead of producing one tall column that stretches the page.
fn source_telemetry_grid(spatial: Option<SpatialDebugSnapshot>) -> gpui::AnyElement {
    let mut grid = div().w_full().flex().flex_wrap().gap_2();
    let Some(snapshot) = spatial else {
        return grid
            .child(
                div()
                    .text_sm()
                    .text_color(text_secondary())
                    .child(crate::i18n::text("ui-waiting-for-scene-74435a", "等待 scene")),
            )
            .into_any_element();
    };
    let visible = snapshot.source_count.min(SOURCE_ROWS);
    let mut shown = 0usize;
    for (index, source) in snapshot.sources[..visible].iter().copied().enumerate() {
        if !source.active {
            continue;
        }
        shown += 1;
        let channel = channel_name(snapshot.layout, index);
        let kind = if matches!(source.kind, SpatialDebugSourceKind::Lfe) {
            "LFE"
        } else {
            "FULL"
        };
        let mut card = div()
            .flex_grow()
            .flex_basis(px(400.0))
            .min_w(px(400.0))
            .p_2p5()
            .rounded_lg()
            .border_1()
            .border_color(dark::border())
            .bg(STAGE_BG)
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(format!("#{:02} {channel} · {kind}", source.source_index)),
                    )
                    .child(div().text_xs().text_color(text_secondary()).child(format!(
                        "az {:+.1}° / el {:+.1}° / {:.2}m",
                        source.azimuth_degrees, source.elevation_degrees, source.distance_meters
                    ))),
            )
            .child(div().text_xs().text_color(rgb(0x76a8c8)).child(format!(
                "input Peak {:+.1} dBFS · RMS {:+.1} dBFS",
                linear_dbfs(source.input_peak),
                linear_dbfs(source.input_rms),
            )))
            .child(div().text_xs().text_color(text_secondary()).child(format!(
                "ITD {:.2}smp · ILD {:+.2}dB · L/R {:.3}/{:.3}",
                source.itd_samples, source.ild_db, source.left_gain, source.right_gain
            )))
            .child(div().text_xs().text_color(text_tertiary()).child(format!(
                "near {:.0}% · shadow {:.0}% · air {:.0}% · direct {:.3}",
                source.near_field_amount * 100.0,
                source.head_shadow_amount * 100.0,
                source.air_absorption_amount * 100.0,
                source.direct_contribution,
            )));
        if matches!(source.kind, SpatialDebugSourceKind::FullRange) {
            let pinna = pinna_cue_telemetry(
                source.azimuth_degrees,
                source.elevation_degrees,
                source.spread,
            );
            card = card.child(div().text_xs().text_color(rgb(0x8f86c9)).child(format!(
                "pinna {:.0}Hz · Q {:.2} · depth {:.2}dB · cue {:.0}% · L/R notch {:.0}/{:.0}Hz",
                pinna.center_hz,
                pinna.q,
                pinna.depth_db,
                pinna.cue_strength * 100.0,
                pinna.left_center_hz,
                pinna.right_center_hz,
            )));
        }
        grid = grid.child(card);
    }
    if shown == 0 {
        grid = grid.child(
            div()
                .text_sm()
                .text_color(text_secondary())
                .child(crate::i18n::text("ui-no-active-sources-25ebd9", "当前没有 active source")),
        );
    }
    grid.into_any_element()
}

fn reflection_telemetry_grid(spatial: Option<SpatialDebugSnapshot>) -> gpui::AnyElement {
    let mut grid = div().w_full().flex().flex_wrap().gap_2();
    let Some(snapshot) = spatial else {
        return grid
            .child(
                div()
                    .text_sm()
                    .text_color(text_secondary())
                    .child(crate::i18n::text("ui-waiting-for-reflection-matrix-58ed6f", "等待 reflection matrix")),
            )
            .into_any_element();
    };
    let mut shown = 0usize;
    for reflection in snapshot.reflections
        [..snapshot.reflection_count.min(snapshot.reflections.len())]
        .iter()
        .copied()
    {
        if !reflection.active {
            continue;
        }
        if shown == REFLECTION_ROWS {
            break;
        }
        shown += 1;
        let source = usize::from(reflection.source_index);
        let channel = channel_name(snapshot.layout, source);
        let card = div()
            .flex_grow()
            .flex_basis(px(400.0))
            .min_w(px(400.0))
            .p_2p5()
            .rounded_lg()
            .border_1()
            .border_color(dark::border())
            .bg(STAGE_BG)
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(WARNING_AMBER)
                            .child(format!(
                                "{channel} · {} · tap {}",
                                wall_label(reflection.wall),
                                reflection.tap_index
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(text_secondary())
                            .child(format!("{:.2} ms", reflection.delay_milliseconds)),
                    ),
            )
            .child(div().text_xs().text_color(text_secondary()).child(format!(
                "path {:.2}m (+{:.2}m) · wet {:.3} · reflect {:.3}",
                reflection.path_length_meters,
                reflection.excess_path_meters,
                reflection.wet_contribution,
                reflection.wall_reflectance
            )))
            .child(div().text_xs().text_color(text_tertiary()).child(format!(
                "arrival az {:+.1}° / el {:+.1}° · L/R delay {:.2}/{:.2} · gain {:.3}/{:.3}",
                reflection.arrival_azimuth_degrees,
                reflection.arrival_elevation_degrees,
                reflection.left_delay_samples,
                reflection.right_delay_samples,
                reflection.left_gain,
                reflection.right_gain
            )));
        grid = grid.child(card);
    }
    if shown == 0 {
        grid = grid.child(
            div()
                .text_sm()
                .text_color(text_secondary())
                .child(crate::i18n::text("ui-no-active-reflections-63ef86", "当前没有 active reflection")),
        );
    }
    grid.into_any_element()
}

fn linear_dbfs(value: f32) -> f32 {
    let value = if value.is_finite() { value.abs() } else { 0.0 };
    if value <= 1.0e-9 {
        -180.0
    } else {
        20.0 * value.log10()
    }
}

fn layout_name(layout: Option<ChannelLayout>) -> &'static str {
    match layout {
        None => "FREE SOURCE",
        Some(ChannelLayout::Stereo) => "STEREO",
        Some(ChannelLayout::Surround5_1) => "5.1",
        Some(ChannelLayout::Surround7_1) => "7.1",
        Some(ChannelLayout::Surround5_1_2) => "5.1.2",
        Some(ChannelLayout::Surround5_1_4) => "5.1.4",
        Some(ChannelLayout::Surround7_1_2) => "7.1.2",
        Some(ChannelLayout::Surround7_1_4) => "7.1.4",
    }
}

fn channel_name(layout: Option<ChannelLayout>, index: usize) -> &'static str {
    let Some(layout) = layout else {
        return "SRC";
    };
    SpeakerLayout::for_layout(layout)
        .role(index)
        .map_or("SRC", |role| role.short_name())
}

fn wall_label(wall: SpatialDebugReflectionWall) -> &'static str {
    match wall {
        SpatialDebugReflectionWall::Left => "LEFT",
        SpatialDebugReflectionWall::Right => "RIGHT",
        SpatialDebugReflectionWall::Front => "FRONT",
        SpatialDebugReflectionWall::Rear => "REAR",
        SpatialDebugReflectionWall::Floor => "FLOOR",
        SpatialDebugReflectionWall::Ceiling => "CEILING",
    }
}
