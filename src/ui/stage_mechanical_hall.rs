use std::f32::consts::{PI, TAU};

use gpui_3d::{Mesh, Vec3};

use super::{GRID_RADIUS, Geometry, PITCH, grid_cell};

const FLOOR_Y: f32 = -0.22;
const WALL_Z: f32 = -8.45;

// The room is one static mesh with the deck. Its details are actual
// geometry, not separate images or per-frame layers.
pub(super) fn build(deck: &mut Geometry, cube: &Mesh) {
    let mut block = |p: [f32; 3], s: [f32; 3], tint| {
        deck.add_box(
            cube,
            Vec3::new(p[0], p[1], p[2]),
            Vec3::new(s[0], s[1], s[2]),
            tint,
        );
    };

    // Foundation beneath slab joints. The individual tiles are shallow enough
    // to read cleanly from a wide or a portrait viewport.
    block(
        [0.0, FLOOR_Y - 0.20, 0.9],
        [25.0, 0.30, 22.0],
        [0.065, 0.075, 0.084],
    );
    for z in -6_i32..=8 {
        for x in -8_i32..=8 {
            let wx = x as f32 * 1.39;
            let wz = z as f32 * 1.39;
            let tone = 0.86 + 0.029 * (x * 37 + z * 19 + x * z).rem_euclid(7) as f32;
            block(
                [wx, FLOOR_Y - 0.044, wz],
                [1.357, 0.075, 1.357],
                [0.27 * tone, 0.276 * tone, 0.279 * tone],
            );
        }
    }

    // Rear gallery, inset service bays and vertical ribs. Leave the near
    // sides open so the foreground never hides the words or the mechanism.
    block(
        [0.0, 1.45, WALL_Z],
        [21.3, 5.2, 0.34],
        [0.118, 0.136, 0.151],
    );
    block(
        [-10.2, 0.90, -3.33],
        [0.31, 4.0, 10.4],
        [0.116, 0.133, 0.15],
    );
    for bay in -4_i32..=4 {
        let x = bay as f32 * 2.27;
        block(
            [x, 1.32, WALL_Z + 0.183],
            [2.09, 2.74, 0.041],
            [0.062, 0.077, 0.094],
        );
        block(
            [x, 1.42, WALL_Z + 0.214],
            [1.92, 2.58, 0.052],
            [0.132, 0.149, 0.162],
        );
        block(
            [x - 1.10, 1.55, WALL_Z + 0.282],
            [0.17, 5.25, 0.22],
            [0.209, 0.224, 0.228],
        );
        block(
            [x, 2.96, WALL_Z + 0.39],
            [1.48, 0.28, 0.26],
            [0.18, 0.195, 0.208],
        );
        if bay % 2 == 0 {
            block(
                [x, 2.91, WALL_Z + 0.536],
                [1.21, 0.074, 0.025],
                [0.27, 0.40, 0.41],
            );
            block(
                [x, 1.31, WALL_Z + 0.258],
                [1.54, 1.38, 0.052],
                [0.064, 0.074, 0.083],
            );
            for louver in 0..5 {
                block(
                    [x, 0.86 + louver as f32 * 0.19, WALL_Z + 0.295],
                    [1.42, 0.081, 0.065],
                    [0.145, 0.161, 0.174],
                );
            }
        } else {
            block(
                [x, 1.54, WALL_Z + 0.27],
                [1.37, 1.43, 0.10],
                [0.108, 0.145, 0.161],
            );
            block(
                [x, 1.69, WALL_Z + 0.328],
                [1.10, 0.83, 0.025],
                [0.071, 0.101, 0.125],
            );
            for light in 0..3 {
                let color = if light == 0 {
                    [0.56, 0.29, 0.085]
                } else {
                    [0.136, 0.39, 0.325]
                };
                block(
                    [x - 0.33 + light as f32 * 0.32, 1.06, WALL_Z + 0.334],
                    [0.099, 0.069, 0.030],
                    color,
                );
            }
        }
    }

    // Catwalk is a solid beam and a few rails, not a transparent texture.
    block(
        [0.0, 0.31, -7.62],
        [19.6, 0.17, 1.30],
        [0.206, 0.224, 0.246],
    );
    block(
        [0.0, 0.26, -6.955],
        [19.6, 0.075, 0.075],
        [0.11, 0.12, 0.129],
    );
    for x in -9..=9 {
        block(
            [x as f32, 0.70, -7.03],
            [0.047, 0.65, 0.048],
            [0.265, 0.227, 0.167],
        );
    }
    for y in [0.66, 1.00] {
        block([0.0, y, -7.03], [18.08, 0.054, 0.055], [0.43, 0.335, 0.181]);
    }
    for (z, y, size) in [(WALL_Z + 0.42, 3.47, 0.12), (WALL_Z + 0.61, 3.71, 0.18)] {
        block([0.0, y, z], [20.5, size, size], [0.205, 0.242, 0.263]);
        for x in -5..=5 {
            block(
                [x as f32 * 1.84, y, z],
                [0.108, size + 0.09, size + 0.095],
                [0.098, 0.12, 0.138],
            );
        }
    }

    // Step-down access on camera right. It is set back from the circular
    // plate so the visible risers add depth but do not cover the moving rods.
    for step in 0..4 {
        let h = 0.1325 * (step + 1) as f32;
        block(
            [7.06, FLOOR_Y + h * 0.5, -5.99 - step as f32 * 0.33],
            [1.21, h, 0.315],
            [0.21, 0.222, 0.226],
        );
    }

    // Two recessed service channels bend into the rear walkway. Spaced
    // crossbars give their depth away even at a distance.
    for x in [-7.65, 7.89] {
        block(
            [x, FLOOR_Y - 0.002, 1.2],
            [0.37, 0.028, 16.2],
            [0.040, 0.052, 0.069],
        );
        for z in -24_i32..=25 {
            block(
                [x, FLOOR_Y + 0.023, z as f32 * 0.31],
                [0.32, 0.045, 0.067],
                [0.152, 0.166, 0.175],
            );
        }
    }

    // Larger-scale detail breaks up the visible service floor without
    // repeating the little blocks that define the kinetic surface.
    for i in 0..24 {
        if i % 6 >= 2 {
            continue;
        }
        let a = TAU * i as f32 / 24.0;
        let (z, x) = a.sin_cos();
        deck.add_box_yaw(
            cube,
            Vec3::new(6.50 * x, FLOOR_Y + 0.012, 6.50 * z),
            Vec3::new(0.36, 0.006, 0.066),
            PI * 0.5 - a,
            [0.35, 0.257, 0.135],
        );
    }
}

pub(super) fn build_collar(deck: &mut Geometry, cube: &Mesh) {
    deck.ring_profile(
        128,
        &[
            (6.36, FLOOR_Y - 0.015, [0.09, 0.10, 0.112]),
            (6.36, -0.168, [0.145, 0.154, 0.165]),
            (6.27, -0.138, [0.25, 0.265, 0.285]),
            (6.10, -0.138, [0.13, 0.143, 0.158]),
            (6.04, -0.105, [0.37, 0.39, 0.41]),
            (6.00, -0.055, [0.40, 0.42, 0.45]),
            (5.88, -0.055, [0.20, 0.22, 0.24]),
            (5.84, -0.103, [0.064, 0.071, 0.080]),
            (5.78, -0.125, [0.145, 0.15, 0.16]),
            (0.0001, -0.125, [0.145, 0.15, 0.16]),
        ],
    );
    for i in 0..48 {
        let a = TAU * (i as f32 + 0.5) / 48.0;
        let (z, x) = a.sin_cos();
        deck.add_box_yaw(
            cube,
            Vec3::new(6.18 * x, -0.13, 6.18 * z),
            Vec3::new(0.065, 0.018, 0.043),
            PI * 0.5 - a,
            [0.36, 0.37, 0.38],
        );
    }
    for z in -GRID_RADIUS..=GRID_RADIUS {
        for x in -GRID_RADIUS..=GRID_RADIUS {
            if !grid_cell(x, z) {
                continue;
            }
            deck.add_box(
                cube,
                Vec3::new(x as f32 * PITCH, -0.106, z as f32 * PITCH),
                Vec3::new(0.518, 0.046, 0.518),
                [0.086, 0.092, 0.099],
            );
        }
    }
}

pub(super) fn build_column(rod: &mut Geometry) {
    let facet = |x: f32, z: f32, y| Vec3::new(x, y, z);
    let points = |y, half: f32| {
        let bar = half * 0.82;
        [
            facet(half, bar, y),
            facet(bar, half, y),
            facet(-bar, half, y),
            facet(-half, bar, y),
            facet(-half, -bar, y),
            facet(-bar, -half, y),
            facet(bar, -half, y),
            facet(half, -bar, y),
        ]
    };
    let layers = [
        (-1.88, 0.179, [0.22, 0.235, 0.253]),
        (-0.185, 0.179, [0.14, 0.154, 0.174]),
        (-0.105, 0.233, [0.30, 0.325, 0.353]),
        (-0.073, 0.244, [0.29, 0.309, 0.332]),
        (-0.025, 0.244, [0.50, 0.52, 0.54]),
        (0.0, 0.221, [0.37, 0.39, 0.41]),
        (0.0, 0.175, [0.27, 0.29, 0.31]),
        (-0.013, 0.160, [0.30, 0.32, 0.34]),
    ];
    for edge in layers.windows(2) {
        let start = points(edge[0].0, edge[0].1);
        let end = points(edge[1].0, edge[1].1);
        for k in 0..8 {
            let n = (k + 1) % 8;
            rod.quad([start[k], end[k], end[n], start[n]], edge[0].2);
        }
    }
    let cap = points(-0.013, 0.160);
    let middle = Vec3::new(0.0, -0.013, 0.0);
    for k in [0, 2, 4, 6] {
        rod.quad([middle, cap[(k + 2) % 8], cap[k + 1], cap[k]], layers[7].2);
    }
}
