use std::{
    f32::consts::TAU,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{Context, IntoElement, Render, WeakEntity, Window, div, prelude::*, rgb};
use gpui_3d::{
    Camera, Light, Material, Mesh, Node, NodeId, Scene, SceneView, Transform, Vec3, Vertex,
};

use super::{shell::MusicApp, theme};
use crate::{audio::visualizer, model::PlaybackState};

#[path = "stage_mechanical_hall.rs"]
mod hall;

const RINGS: usize = 12;
const REST_Y: f32 = 0.04;
const FRAME_INTERVAL: Duration = Duration::from_millis(32);
const GRID_RADIUS: i32 = 11;
const PITCH: f32 = 0.526;
const BACKGROUND: u32 = 0x14171a;

/// Both packaged Android renderers embed the GPUI 3D scene-view shaders.
pub(super) fn is_available(cx: &gpui::App) -> bool {
    #[cfg(target_os = "android")]
    {
        cx.try_global::<crate::android::ActiveRenderer>().is_some_and(|renderer| {
            matches!(
                renderer.0,
                gpui::RendererBackend::NovaOpenGl | gpui::RendererBackend::NovaVulkan
            )
        })
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = cx;
        true
    }
}

/// Fictional mechanical stage prop. Its dimensions and movement are chosen
/// only for composition; the motion visualizes music, not a reactor simulation.
pub(super) struct MechanicalStage {
    parent: WeakEntity<MusicApp>,
    scene: Option<MechanicalScene>,
    build_attempted: bool,
    spectrum: [f32; RINGS],
    heights: [f32; RINGS],
    sequence: u64,
    last_signal: Option<Instant>,
    was_running: bool,
}

impl MechanicalStage {
    pub(super) fn new(parent: WeakEntity<MusicApp>) -> Self {
        Self {
            parent,
            scene: None,
            build_attempted: false,
            spectrum: [0.0; RINGS],
            heights: [0.0; RINGS],
            sequence: 0,
            last_signal: None,
            was_running: false,
        }
    }
}

impl Drop for MechanicalStage {
    fn drop(&mut self) {
        visualizer::set_mechanical_enabled(false);
    }
}

impl Render for MechanicalStage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let playing = self.parent.upgrade().is_some_and(|parent| {
            let app = parent.read(cx);
            let state = app
                .engine
                .as_ref()
                .map_or(app.snapshot.state, |engine| engine.progress().0);
            app.stage_open && state == PlaybackState::Playing
        });

        if !self.build_attempted {
            self.build_attempted = true;
            match build_scene() {
                Ok(scene) => self.scene = Some(scene),
                Err(error) => tracing::warn!(%error, "could not build the mechanical stage mesh"),
            }
        }

        let reduced_motion = theme::prefers_reduced_motion();
        let running = self.scene.is_some()
            && playing
            && !reduced_motion
            && window.visibility().is_visible()
            && !window.is_minimized();
        if running && !self.was_running {
            self.sequence = visualizer::mechanical_sequence();
            self.last_signal = None;
            self.spectrum = [0.0; RINGS];
        }
        self.was_running = running;
        visualizer::set_mechanical_enabled(running);
        if running {
            let now = Instant::now();
            if let Some(frame) = visualizer::mechanical_after(self.sequence) {
                self.sequence = frame.sequence;
                self.last_signal = Some(now);
                self.spectrum = ring_targets(&frame.bands);
            } else if self
                .last_signal
                .is_none_or(|last| now.duration_since(last) > Duration::from_millis(135))
            {
                self.spectrum = [0.0; RINGS];
            }
            for (height, target) in self.heights.iter_mut().zip(self.spectrum) {
                *height = ease_height(*height, target);
            }
            window.request_invalidation_for(cx.entity_id(), now + FRAME_INTERVAL, cx);
        } else if reduced_motion {
            self.heights = [0.0; RINGS];
        }
        if let Some(scene) = &mut self.scene {
            scene.apply_heights(self.heights);
        }

        let viewport = window.viewport_size();
        let aspect = f32::from(viewport.width) / f32::from(viewport.height).max(1.0);
        div()
            .absolute()
            .inset_0()
            .overflow_hidden()
            .bg(rgb(BACKGROUND))
            .children(self.scene.as_ref().map(|scene| {
                let frame = scene.view.with_camera(camera(aspect));
                gpui_3d::scene_view::element(Arc::new(frame))
            }))
    }
}

fn camera(aspect: f32) -> Camera {
    let vertical_fov = 0.64_f32;
    let fit = 1.26 / aspect.clamp(0.55, 1.26);
    let target = Vec3::new(0.0, -0.12, -0.65);
    Camera::perspective(
        target + Vec3::new(6.1, 15.6, 11.1) * fit,
        target,
        Vec3::Y,
        vertical_fov,
        0.1,
        78.0,
    )
}

fn grid_cell(x: i32, z: i32) -> bool {
    x * x + z * z <= GRID_RADIUS * GRID_RADIUS
}

fn ring_targets(bands: &[f32; visualizer::VISUALIZER_BANDS]) -> [f32; RINGS] {
    // The shared analyzer spaces its probe frequencies logarithmically.
    // Narrow bass rings progress toward wider mid and treble bands.
    const EDGES: [usize; RINGS + 1] = [0, 8, 13, 17, 21, 25, 30, 35, 40, 45, 50, 55, 61];
    std::array::from_fn(|i| {
        let peak = bands[EDGES[i]..EDGES[i + 1]]
            .iter()
            .copied()
            .filter(|value| value.is_finite())
            .fold(0.0_f32, f32::max);
        let energy = ((peak - 0.17) / 0.83).clamp(0.0, 1.0);
        energy * (0.42 + energy * 0.58) * (1.65 - i as f32 * 0.050)
    })
}

fn ease_height(old: f32, target: f32) -> f32 {
    let factor = if target > old { 0.76 } else { 0.31 };
    let next = old + (target - old) * factor;
    if next < 0.002 { 0.0 } else { next }
}

struct Column {
    id: NodeId,
    ring: usize,
    gain: f32,
}

struct MechanicalScene {
    view: SceneView,
    columns: Vec<Column>,
    heights: [f32; RINGS],
}

impl MechanicalScene {
    fn apply_heights(&mut self, heights: [f32; RINGS]) {
        let changed = std::array::from_fn::<_, RINGS, _>(|i| {
            (heights[i] - self.heights[i]).abs() >= 0.002
                || (heights[i] == 0.0 && self.heights[i] != 0.0)
        });
        if !changed.iter().any(|&dirty| dirty) {
            return;
        }
        // Scene forks share unchanged node pages and all immutable meshes.
        let mut scene = self.view.scene().fork();
        for col in &self.columns {
            if changed[col.ring]
                && let Some(node) = scene.node_mut(col.id)
            {
                node.transform.translation.y = REST_Y + heights[col.ring] * col.gain;
            }
        }
        for (i, dirty) in changed.into_iter().enumerate() {
            if dirty {
                self.heights[i] = heights[i];
            }
        }
        self.view = self.view.with_scene(Arc::new(scene));
    }
}

fn build_scene() -> anyhow::Result<MechanicalScene> {
    let make_surface = |metallic, roughness, color| {
        let mut mat = Material::new();
        mat.metallic = metallic;
        mat.roughness = roughness;
        mat.base_color = color;
        mat.double_sided = false;
        Arc::new(mat)
    };
    let concrete = make_surface(0.0, 0.88, [0.48, 0.48, 0.48, 1.0]);
    let frame = make_surface(0.40, 0.65, [0.60, 0.61, 0.65, 1.0]);
    let steel = [
        make_surface(0.53, 0.50, [0.62, 0.64, 0.66, 1.0]),
        make_surface(0.48, 0.58, [0.46, 0.48, 0.51, 1.0]),
        make_surface(0.53, 0.52, [0.68, 0.66, 0.61, 1.0]),
    ];
    let cube = Mesh::cube();
    let mut room = Geometry::default();
    let mut deck = Geometry::default();
    let mut rod = Geometry::default();
    let mut columns = Vec::new();
    let mut scene = Scene::new();

    hall::build(&mut room, &cube);
    hall::build_collar(&mut deck, &cube);
    scene.insert(
        None,
        Node::new()
            .with_mesh(room.finish()?)
            .with_materials([concrete]),
    )?;
    scene.insert(
        None,
        Node::new()
            .with_mesh(deck.finish()?)
            .with_materials([frame]),
    )?;
    for light in [
        Light::Ambient {
            color: [0.87, 0.93, 1.0],
            intensity: 0.43,
        },
        Light::Directional {
            direction: Vec3::new(0.58, -1.0, 0.36),
            color: [1.0, 0.95, 0.87],
            intensity: 1.02,
        },
        Light::Directional {
            direction: Vec3::new(-0.48, -0.80, -0.57),
            color: [0.70, 0.81, 1.0],
            intensity: 0.43,
        },
    ] {
        scene.insert(None, Node::new().with_light(light))?;
    }
    hall::build_column(&mut rod);
    let rod = rod.finish()?;
    for z in -GRID_RADIUS..=GRID_RADIUS {
        for x in -GRID_RADIUS..=GRID_RADIUS {
            if !grid_cell(x, z) {
                continue;
            }
            let id = scene.insert(
                None,
                Node::new()
                    .with_mesh(rod.clone())
                    .with_materials([steel[match (x * 37 + z * 79 + x * z * 11).rem_euclid(29) {
                        0..=3 => 1,
                        4..=6 => 2,
                        _ => 0,
                    }]
                    .clone()])
                    .with_transform(Transform {
                        translation: Vec3::new(x as f32 * PITCH, REST_Y, z as f32 * PITCH),
                        ..Transform::IDENTITY
                    }),
            )?;
            let distance = ((x * x + z * z) as f32).sqrt() / GRID_RADIUS as f32;
            let ring = ((distance * RINGS as f32) as usize).min(RINGS - 1);
            let gain = 0.78 + 0.055 * (x * 17 + z * 7 + x * z).rem_euclid(5) as f32;
            columns.push(Column { id, ring, gain });
        }
    }
    Ok(MechanicalScene {
        view: SceneView::new(Arc::new(scene), camera(1.6)),
        columns,
        heights: [0.0; RINGS],
    })
}

#[derive(Default)]
struct Geometry {
    vertices: Vec<Vertex>,
    indices: Vec<u32>,
}

impl Geometry {
    fn add_box(&mut self, cube: &Mesh, center: Vec3, size: Vec3, tint: [f32; 3]) {
        self.add_box_yaw(cube, center, size, 0.0, tint);
    }

    fn add_box_yaw(&mut self, cube: &Mesh, center: Vec3, size: Vec3, yaw: f32, tint: [f32; 3]) {
        let offset = self.vertices.len() as u32;
        let (sin, cos) = yaw.sin_cos();
        let rotate = |v: Vec3| Vec3::new(cos * v.x + sin * v.z, v.y, cos * v.z - sin * v.x);
        self.vertices.extend(cube.vertices().iter().map(|vertex| {
            let v = vertex.position;
            let normal = rotate(vertex.normal);
            Vertex {
                position: center + rotate(Vec3::new(v.x * size.x, v.y * size.y, v.z * size.z)),
                normal,
                color: [tint[0], tint[1], tint[2], 1.0],
                ..*vertex
            }
        }));
        self.indices
            .extend(cube.indices().iter().map(|i| offset + *i));
    }

    fn quad(&mut self, positions: [Vec3; 4], tint: [f32; 3]) {
        let start = self.vertices.len() as u32;
        let normal = (positions[1] - positions[0])
            .cross(positions[2] - positions[0])
            .normalized()
            .expect("stage geometry has non-degenerate quads");
        self.vertices.extend(positions.map(|position| Vertex {
            position,
            normal,
            color: [tint[0], tint[1], tint[2], 1.0],
            uv: gpui_3d::Vec2::ZERO,
        }));
        self.indices
            .extend([start, start + 1, start + 2, start, start + 2, start + 3]);
    }

    fn ring_profile(&mut self, sectors: usize, profile: &[(f32, f32, [f32; 3])]) {
        for edge in profile.windows(2) {
            let (r0, y0, tint) = edge[0];
            let (r1, y1, _) = edge[1];
            for i in 0..sectors {
                let point = |j, r, y| {
                    let (sin, cos) = (TAU * j as f32 / sectors as f32).sin_cos();
                    Vec3::new(r * cos, y, r * sin)
                };
                self.quad(
                    [
                        point(i, r0, y0),
                        point(i, r1, y1),
                        point(i + 1, r1, y1),
                        point(i + 1, r0, y0),
                    ],
                    tint,
                );
            }
        }
    }

    fn finish(self) -> anyhow::Result<Arc<Mesh>> {
        Ok(Arc::new(Mesh::new(self.vertices, self.indices)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_and_invalid_samples_do_not_raise_columns() {
        assert_eq!(
            ring_targets(&[0.0; visualizer::VISUALIZER_BANDS]),
            [0.0; RINGS]
        );
        assert_eq!(
            ring_targets(&[f32::NAN; visualizer::VISUALIZER_BANDS]),
            [0.0; RINGS]
        );
        let mut height = 1.5;
        for _ in 0..25 {
            height = ease_height(height, 0.0);
        }
        assert_eq!(height, 0.0);
    }

    #[test]
    fn bass_and_treble_raise_separate_rings() {
        for (bin, ring) in [(3, 0), (28, 5), (57, RINGS - 1)] {
            let mut bands = [0.0; visualizer::VISUALIZER_BANDS];
            bands[bin] = 0.92;
            let targets = ring_targets(&bands);
            assert!(targets[ring] > 0.80);
            assert_eq!(targets.iter().filter(|&&v| v > 0.0).count(), 1);
        }
    }
}
