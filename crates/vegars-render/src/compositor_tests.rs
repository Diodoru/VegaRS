//! GPU tests of the compositor: every pass is checked against its CPU
//! reference. They need a graphics adapter and are skipped without one.

use std::collections::HashMap;
use std::sync::Arc;

use vegars_core::{
    BlendMode, ChromaKey, Direction, Mask, MaskShape, MediaId, MediaSource, TextStyle, Time, Transform2D, Transition,
    TransitionKind, VideoFx, Wheels,
};
use vegars_media::color::{yuv_to_rgb, ColorMatrix};
use vegars_media::{PixelLayout, VideoFrame};

use crate::compositor::{Compositor, FrameSource};
use crate::scene::{Adjustment, Layer, LayerContent, Scene, TrackScene, TransitionScene};
use crate::testutil::device;

#[derive(Default)]
struct Frames(HashMap<MediaId, Arc<VideoFrame>>);

impl FrameSource for Frames {
    fn frame(&mut self, media: MediaId, _source: Time, _reversed: bool) -> Option<Arc<VideoFrame>> {
        self.0.get(&media).cloned()
    }
}

/// The rendered picture, with pixel access as floats.
struct Picture {
    size: (u32, u32),
    pixels: Vec<u8>,
}

impl Picture {
    fn at(&self, x: u32, y: u32) -> [f32; 3] {
        let offset = ((y * self.size.0 + x) * 4) as usize;
        [0, 1, 2].map(|channel| f32::from(self.pixels[offset + channel]) / 255.0)
    }

    fn centre(&self) -> [f32; 3] {
        self.at(self.size.0 / 2, self.size.1 / 2)
    }
}

fn render_with(scene: &Scene, frames: &mut Frames, size: (u32, u32)) -> Option<Picture> {
    let (device, queue) = device()?;
    let mut compositor = Compositor::new(device, queue);
    compositor.resize(size.0, size.1);
    compositor.render(scene, frames, 1.0);
    let pixels = compositor.read_pixels();
    assert_eq!(pixels.len(), (size.0 * size.1 * 4) as usize);
    Some(Picture { size, pixels })
}

fn render(scene: &Scene) -> Option<Picture> {
    render_with(scene, &mut Frames::default(), (64, 36))
}

fn close(actual: [f32; 3], expected: [f32; 3]) -> bool {
    actual.iter().zip(expected).all(|(a, e)| (a - e).abs() <= 2.5 / 255.0)
}

fn solid(color: [f32; 3], gain: f32) -> Layer {
    Layer {
        content: LayerContent::Solid { color: [color[0], color[1], color[2], 1.0] },
        gain,
        fx: VideoFx::default(),
        lut: None,
        transform: Transform2D::default(),
    }
}

fn track(layers: Vec<Layer>) -> TrackScene {
    TrackScene { level: 1.0, layers, ..Default::default() }
}

fn media(id: u64) -> Layer {
    Layer {
        content: LayerContent::Media {
            media: MediaId(id),
            source: Time::ZERO,
            reversed: false,
            turns: 0,
            pixel_aspect: 1.0,
        },
        gain: 1.0,
        fx: VideoFx::default(),
        lut: None,
        transform: Transform2D::default(),
    }
}

/// A white title in the middle of the frame.
fn title(text: &str, size: f32) -> Layer {
    let content = LayerContent::Text {
        text: text.into(),
        size,
        color: [255, 255, 255, 255],
        position: [0.5, 0.5],
        style: Default::default(),
    };
    Layer { content, ..solid([0.0; 3], 1.0) }
}

fn frame(width: u32, height: u32, layout: PixelLayout, planes: Vec<Vec<u8>>) -> Arc<VideoFrame> {
    Arc::new(VideoFrame {
        width,
        height,
        layout,
        matrix: ColorMatrix::Bt709,
        full_range: false,
        planes,
        index: 0,
        end: 1,
    })
}

const ORANGE: [f32; 3] = [0.8, 0.4, 0.1];
const TEAL: [f32; 3] = [0.1, 0.5, 0.6];

#[test]
fn an_empty_scene_is_black_and_a_solid_layer_fills_the_frame() {
    let Some(empty) = render(&Scene::default()) else { return };
    assert!(close(empty.centre(), [0.0; 3]));

    let picture = render(&Scene { tracks: vec![track(vec![solid(ORANGE, 1.0)])] }).unwrap();
    for (x, y) in [(0, 0), (63, 0), (0, 35), (63, 35), (32, 18)] {
        assert!(close(picture.at(x, y), ORANGE), "at ({x}, {y}): {:?}", picture.at(x, y));
    }
}

#[test]
fn gain_and_track_level_set_the_opacity() {
    let faded = Scene { tracks: vec![track(vec![solid(ORANGE, 0.5)])] };
    let Some(picture) = render(&faded) else { return };
    assert!(close(picture.centre(), ORANGE.map(|channel| channel * 0.5)));

    // An upper track at 25 % over an opaque lower one.
    let upper = TrackScene { level: 0.25, ..track(vec![solid(TEAL, 1.0)]) };
    let stacked = Scene { tracks: vec![track(vec![solid(ORANGE, 1.0)]), upper] };
    let expected = [0, 1, 2].map(|i| ORANGE[i] * 0.75 + TEAL[i] * 0.25);
    assert!(close(render(&stacked).unwrap().centre(), expected));
}

#[test]
fn a_crossfade_is_the_weighted_sum_of_both_events() {
    for (out_gain, in_gain) in [(0.75, 0.25), (0.5, 0.5), (0.1, 0.9)] {
        let scene = Scene { tracks: vec![track(vec![solid(ORANGE, out_gain), solid(TEAL, in_gain)])] };
        let Some(picture) = render(&scene) else { return };
        let expected = [0, 1, 2].map(|i| ORANGE[i] * out_gain + TEAL[i] * in_gain);
        assert!(close(picture.centre(), expected), "{out_gain}/{in_gain}: {:?}", picture.centre());
    }
    // Non-linear curves can add up to more than 1: the sum is normalised, not clipped.
    let hot = Scene { tracks: vec![track(vec![solid(ORANGE, 0.9), solid(TEAL, 0.9)])] };
    let expected = [0, 1, 2].map(|i| (ORANGE[i] + TEAL[i]) / 2.0);
    assert!(close(render(&hot).unwrap().centre(), expected));
}

#[test]
fn colour_grading_matches_the_cpu_reference() {
    let grades = [
        VideoFx { exposure: 1.0, ..Default::default() },
        VideoFx { exposure: -1.5, ..Default::default() },
        VideoFx { contrast: 0.6, ..Default::default() },
        VideoFx { saturation: 0.0, ..Default::default() },
        VideoFx { saturation: 1.8, ..Default::default() },
        VideoFx { temperature: 0.7, tint: -0.4, ..Default::default() },
        VideoFx { exposure: 0.4, contrast: -0.3, saturation: 1.3, temperature: -0.5, tint: 0.6, ..Default::default() },
        VideoFx {
            wheels: Wheels { lift: [0.1, 0.0, -0.05], gamma: [1.4, 0.8, 1.0], gain: [0.9, 1.1, 1.3] },
            contrast: 0.2,
            ..Default::default()
        },
    ];
    for fx in grades {
        for color in [ORANGE, TEAL, [0.5, 0.5, 0.5]] {
            let scene = Scene { tracks: vec![track(vec![Layer { fx, ..solid(color, 1.0) }])] };
            let Some(picture) = render(&scene) else { return };
            assert!(close(picture.centre(), fx.grade(color)), "{fx:?} on {color:?}: {:?}", picture.centre());
        }
    }
}

#[test]
fn keyed_colours_let_the_track_below_through() {
    let key = ChromaKey { enabled: true, ..Default::default() };
    let fx = VideoFx { key, contrast: 0.1, ..Default::default() };
    // The background, its shades up to the subject, and colours to keep.
    let shades = (0..=8).map(|step| {
        let t = step as f32 / 8.0;
        [0.8 * t, 0.69 - 0.09 * t, 0.25 + 0.25 * t]
    });
    for color in shades.chain([ORANGE, TEAL, [0.45, 0.6, 0.5]]) {
        let above = track(vec![Layer { fx, ..solid(color, 1.0) }]);
        let Some(picture) = render(&Scene { tracks: vec![track(vec![solid(ORANGE, 1.0)]), above] }) else { return };
        let (rgb, alpha) = key.apply(color);
        let graded = fx.grade(rgb);
        let expected = [0, 1, 2].map(|i| graded[i] * alpha + ORANGE[i] * (1.0 - alpha));
        assert!(close(picture.centre(), expected), "{color:?}: {:?}, not {expected:?}", picture.centre());
    }
}

/// Points of a 64 by 36 picture where a mask is checked: away from its edges
/// when they are sharp.
fn checked(mask: Mask, aspect: f32) -> impl Iterator<Item = ((u32, u32), f32)> {
    let points = (1..36).step_by(5).flat_map(|y| (1..64).step_by(6).map(move |x| (x, y)));
    points.filter_map(move |(x, y)| {
        let at = |dx: f32, dy: f32| mask.coverage([(x as f32 + 0.5 + dx) / 64.0, (y as f32 + 0.5 + dy) / 36.0], aspect);
        let around = [at(-1.0, 0.0), at(1.0, 0.0), at(0.0, -1.0), at(0.0, 1.0)];
        let sharp = around.iter().any(|value| (value - at(0.0, 0.0)).abs() > 0.3);
        (!sharp).then(|| ((x, y), at(0.0, 0.0)))
    })
}

#[test]
fn a_mask_shows_part_of_a_layer() {
    let ellipse = Mask { shape: MaskShape::Ellipse, center: [0.4, 0.55], feather: 0.3, ..Default::default() };
    let bar = Mask { shape: MaskShape::Rectangle, size: [0.7, 0.3], rotation: 30.0, feather: 0.0, ..ellipse };
    for mask in [ellipse, bar, Mask { inverted: true, ..ellipse }] {
        let fx = VideoFx { mask, ..Default::default() };
        let tracks = vec![track(vec![solid(TEAL, 1.0)]), track(vec![Layer { fx, ..solid(ORANGE, 1.0) }])];
        let Some(picture) = render(&Scene { tracks }) else { return };
        for ((x, y), shown) in checked(mask, 64.0 / 36.0) {
            let expected = [0, 1, 2].map(|i| ORANGE[i] * shown + TEAL[i] * (1.0 - shown));
            assert!(close(picture.at(x, y), expected), "{mask:?} at ({x}, {y}): {:?}", picture.at(x, y));
        }
    }
}

#[test]
fn a_masked_adjustment_changes_only_a_part() {
    let mask = Mask { shape: MaskShape::Rectangle, size: [0.5, 0.5], feather: 0.0, ..Default::default() };
    // Blurred too: on a flat colour it changes nothing, but it takes one more pass.
    let fx = VideoFx { saturation: 0.0, blur: 6.0, mask, ..Default::default() };
    let adjust =
        TrackScene { level: 1.0, adjustments: vec![Adjustment { fx, lut: None, amount: 0.8 }], ..Default::default() };
    let Some(picture) = render(&Scene { tracks: vec![track(vec![solid(ORANGE, 1.0)]), adjust] }) else { return };
    let graded = fx.grade(ORANGE);
    assert!(close(picture.centre(), [0, 1, 2].map(|i| ORANGE[i] * 0.2 + graded[i] * 0.8)), "{:?}", picture.centre());
    assert!(close(picture.at(3, 3), ORANGE) && close(picture.at(60, 18), ORANGE));
}

#[test]
fn luts_apply_to_layers_and_to_adjustments() {
    let path = std::env::temp_dir().join(format!("vegars-lut-{}.cube", std::process::id()));
    // Five steps: warmer lights and bluer shadows.
    let step = |n: usize| n as f32 / 4.0;
    let colors = (0..125).map(|n| [step(n % 5), step(n / 5 % 5), step(n / 25)]);
    let lines: String =
        colors.map(|[r, g, b]| format!("{} {} {}\n", r * r, 0.1 + 0.8 * g, 0.3 + 0.5 * b * r)).collect();
    std::fs::write(&path, format!("LUT_3D_SIZE 5\n{lines}")).unwrap();
    let cube = crate::lut::Cube::read(&path).unwrap();
    let lut = |amount| Some(vegars_core::LutUse { id: vegars_core::LutId(1), amount });
    for color in [ORANGE, TEAL, [0.02, 0.97, 0.5], [1.0; 3], [0.0; 3]] {
        let fx = VideoFx { lut: lut(0.6), contrast: 0.2, ..Default::default() };
        let graded = fx.grade(color);
        let looked_up = cube.apply(graded);
        let expected = [0, 1, 2].map(|i| graded[i] * 0.4 + looked_up[i] * 0.6);
        let layer = Layer { fx, lut: Some(path.clone()), ..solid(color, 1.0) };
        let Some(picture) = render(&Scene { tracks: vec![track(vec![layer])] }) else { return };
        assert!(close(picture.centre(), expected), "{color:?}: {:?}, not {expected:?}", picture.centre());

        let adjustments = vec![Adjustment { fx, lut: Some(path.clone()), amount: 1.0 }];
        let above = TrackScene { level: 1.0, adjustments, ..Default::default() };
        let picture = render(&Scene { tracks: vec![track(vec![solid(color, 1.0)]), above] }).unwrap();
        assert!(close(picture.centre(), expected), "{color:?}: {:?}, not {expected:?}", picture.centre());
    }
    // A file that is gone leaves the picture as it is.
    let layer = Layer {
        fx: VideoFx { lut: lut(1.0), ..Default::default() },
        lut: Some("Z:/absente.cube".into()),
        ..solid(ORANGE, 1.0)
    };
    assert!(close(render(&Scene { tracks: vec![track(vec![layer])] }).unwrap().centre(), ORANGE));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn files_are_read_again_when_they_changed() {
    let Some((device, queue)) = device() else { return };
    let mut compositor = Compositor::new(device, queue);
    compositor.resize(16, 16);
    let path = std::env::temp_dir().join(format!("vegars-lut-again-{}.cube", std::process::id()));
    let fx =
        VideoFx { lut: Some(vegars_core::LutUse { id: vegars_core::LutId(1), amount: 1.0 }), ..Default::default() };
    let layer = Layer { fx, lut: Some(path.clone()), ..solid([1.0; 3], 1.0) };
    let scene = Scene { tracks: vec![track(vec![layer])] };
    // A table that turns everything into one level of grey.
    let write = |level: &str| {
        std::fs::write(&path, format!("LUT_3D_SIZE 2\n{}", format!("{level} {level} {level}\n").repeat(8)))
    };
    let mut shown = || {
        compositor.retry_failed();
        compositor.render(&scene, &mut Frames::default(), 1.0);
        compositor.read_pixels()[0]
    };
    // Missing at first, then there, written again, and gone: it stays as it was.
    assert_eq!(shown(), 255);
    write("0.2").unwrap();
    assert_eq!(shown(), 51);
    write("0.60").unwrap();
    assert_eq!(shown(), 153);
    std::fs::remove_file(&path).unwrap();
    assert_eq!(shown(), 153);
}

#[test]
fn an_adjustment_event_grades_the_tracks_below_it_only() {
    let fx = VideoFx { saturation: 0.0, ..Default::default() };
    let adjust = |amount| TrackScene {
        level: 1.0,
        adjustments: vec![Adjustment { fx, lut: None, amount }],
        ..Default::default()
    };
    let below = || track(vec![solid(ORANGE, 1.0)]);

    let Some(full) = render(&Scene { tracks: vec![below(), adjust(1.0)] }) else { return };
    assert!(close(full.centre(), fx.grade(ORANGE)));

    // At half strength the result is half-way.
    let half = render(&Scene { tracks: vec![below(), adjust(0.5)] }).unwrap();
    let graded = fx.grade(ORANGE);
    assert!(close(half.centre(), [0, 1, 2].map(|i| (ORANGE[i] + graded[i]) / 2.0)));

    // A track above the adjustment is not affected by it.
    let above = TrackScene { level: 0.5, ..track(vec![solid(TEAL, 1.0)]) };
    let mixed = render(&Scene { tracks: vec![below(), adjust(1.0), above] }).unwrap();
    assert!(close(mixed.centre(), [0, 1, 2].map(|i| (graded[i] + TEAL[i]) / 2.0)));
}

#[test]
fn yuv_frames_are_converted_like_the_cpu_reference() {
    // (Y, U, V) code values: red, a blue-ish tone, mid grey.
    for (y, u, v) in [(63_u8, 102_u8, 240_u8), (60, 200, 110), (126, 128, 128)] {
        let planar = frame(4, 4, PixelLayout::Yuv420p, vec![vec![y; 16], vec![u; 4], vec![v; 4]]);
        let semi = frame(4, 4, PixelLayout::Nv12, vec![vec![y; 16], [u, v].repeat(4)]);
        let expected = yuv_to_rgb(y, u, v, ColorMatrix::Bt709, false);
        for source in [planar, semi] {
            let mut frames = Frames(HashMap::from([(MediaId(1), source)]));
            let scene = Scene { tracks: vec![track(vec![media(1)])] };
            let Some(picture) = render_with(&scene, &mut frames, (32, 32)) else { return };
            assert!(close(picture.centre(), expected), "({y}, {u}, {v}): {:?} vs {expected:?}", picture.centre());
        }
    }
}

#[test]
fn pictures_keep_their_shape_and_their_transparency() {
    // A square, half-transparent green picture over an opaque orange track.
    let green = frame(2, 2, PixelLayout::Rgba, vec![[0, 255, 0, 128].repeat(4)]);
    let mut frames = Frames(HashMap::from([(MediaId(7), green)]));
    let scene = Scene { tracks: vec![track(vec![solid(ORANGE, 1.0)]), track(vec![media(7)])] };
    let Some(picture) = render_with(&scene, &mut frames, (64, 32)) else { return };

    let alpha = 128.0 / 255.0;
    let blended = [0, 1, 2].map(|i| ORANGE[i] * (1.0 - alpha) + [0.0, 1.0, 0.0][i] * alpha);
    assert!(close(picture.centre(), blended), "{:?}", picture.centre());
    // The square picture is fitted in the 2:1 frame: the sides show the track below.
    assert!(close(picture.at(4, 16), ORANGE));
    assert!(close(picture.at(59, 16), ORANGE));
    assert!(close(picture.at(20, 2), blended));
}

#[test]
fn the_colour_of_what_is_transparent_does_not_show_at_the_edges() {
    // Shapes over their own colour: a white logo, black where it is transparent
    // as most tools write it, the opposite, and a white title.
    let logo = |shape: [u8; 4], around: [u8; 4]| {
        let is_shape = |n| (2..6).contains(&(n % 8)) && (2..6).contains(&(n / 8));
        let texels = (0..64).flat_map(|n| if is_shape(n) { shape } else { around });
        frame(8, 8, PixelLayout::Rgba, vec![texels.collect()])
    };
    let mut frames = Frames(HashMap::from([
        (MediaId(1), logo([255; 4], [0; 4])),
        (MediaId(2), logo([0, 0, 0, 255], [255, 255, 255, 0])),
    ]));
    for (shape, light) in [(media(1), 1.0), (media(2), 0.0), (title("WAM", 0.4), 1.0)] {
        for scale in [0.4, 1.0, 1.7] {
            let transform = Transform2D { scale: [scale; 2], rotation: 10.0, ..Default::default() };
            let shape = Layer { transform, ..shape.clone() };
            let scene = Scene { tracks: vec![track(vec![solid([light; 3], 1.0)]), track(vec![shape])] };
            let Some(picture) = render_with(&scene, &mut frames, (160, 90)) else { return };
            let wrong = (0..160 * 90).map(|n| picture.at(n % 160, n / 160)).find(|pixel| !close(*pixel, [light; 3]));
            assert_eq!(wrong, None, "over {light}, at {scale}");
        }
    }
}

#[test]
fn thin_details_do_not_come_and_go_in_reduced_pictures() {
    let Some((device, queue)) = device() else { return };
    let mut compositor = Compositor::new(device, queue);
    // Four times smaller, then fifteen times.
    for (width, height) in [(16, 90), (4, 24)] {
        compositor.resize(width, height);
        for offset in 0..8 {
            // A white line of two pixels, at places one pixel apart.
            let texels = || (0..64 * 360).map(|n| (176 + offset..178 + offset).contains(&(n / 64)));
            let luma = texels().map(|white| if white { 235 } else { 16 }).collect();
            let video = frame(64, 360, PixelLayout::Yuv420p, vec![luma, vec![128; 32 * 180], vec![128; 32 * 180]]);
            let photo = texels().flat_map(|white| if white { [255; 4] } else { [0, 0, 0, 255] }).collect();
            let photo = frame(64, 360, PixelLayout::Rgba, vec![photo]);
            for picture in [video, photo] {
                let mut frames = Frames(HashMap::from([(MediaId(1), picture)]));
                compositor.render(&Scene { tracks: vec![track(vec![media(1)])] }, &mut frames, 1.0);
                let pixels = compositor.read_pixels();
                // All its light is there, wherever it falls.
                let column = pixels.iter().skip(8).step_by(width as usize * 4);
                let light = column.map(|level| f32::from(*level)).sum::<f32>() / 255.0;
                let expected = 2.0 * height as f32 / 360.0;
                assert!(
                    (0.7..1.3).contains(&(light / expected)),
                    "{light} for {expected}, line {offset}, {height} rows"
                );
            }
        }
    }
}

#[test]
fn pan_crop_places_layers_like_the_reference_geometry() {
    let placed =
        |transform: Transform2D| Scene { tracks: vec![track(vec![Layer { transform, ..solid(ORANGE, 1.0) }])] };
    let black = [0.0; 3];

    // Half size, centred: the middle half of the frame is covered.
    let Some(small) = render(&placed(Transform2D { scale: [0.5, 0.5], ..Default::default() })) else { return };
    assert!(close(small.centre(), ORANGE));
    assert!(close(small.at(20, 12), ORANGE) && close(small.at(43, 24), ORANGE));
    assert!(close(small.at(12, 18), black) && close(small.at(32, 5), black));

    // Moved right by half a frame: only the right half is covered.
    let moved = render(&placed(Transform2D { position: [0.5, 0.0], ..Default::default() })).unwrap();
    assert!(close(moved.at(10, 18), black) && close(moved.at(54, 18), ORANGE));

    // Moved down: the top is uncovered.
    let lowered = render(&placed(Transform2D { position: [0.0, 0.5], ..Default::default() })).unwrap();
    assert!(close(lowered.at(32, 4), black) && close(lowered.at(32, 30), ORANGE));
}

#[test]
fn rotation_is_clockwise() {
    // A 2:1 picture, red on the left and blue on the right, turned a quarter
    // clockwise in a square frame: red ends up at the top, blue at the bottom.
    let pixels = [[255, 0, 0, 255], [0, 0, 255, 255]].concat();
    let two_tone = frame(2, 1, PixelLayout::Rgba, vec![pixels]);
    let mut frames = Frames(HashMap::from([(MediaId(3), two_tone)]));
    let turned = Layer { transform: Transform2D { rotation: 90.0, ..Default::default() }, ..media(3) };
    let scene = Scene { tracks: vec![track(vec![turned])] };
    let Some(picture) = render_with(&scene, &mut frames, (32, 32)) else { return };

    assert!(close(picture.at(16, 3), [1.0, 0.0, 0.0]), "top {:?}", picture.at(16, 3));
    assert!(close(picture.at(16, 28), [0.0, 0.0, 1.0]), "bottom {:?}", picture.at(16, 28));
    // The picture is half as wide as it is tall: the sides are empty.
    assert!(close(picture.at(2, 16), [0.0; 3]));
}

#[test]
fn blur_spreads_edges_and_leaves_flat_areas_alone() {
    // Left half white, right half black.
    let mut pixels = Vec::new();
    for _row in 0..32 {
        for column in 0..32 {
            pixels.extend(if column < 16 { [255, 255, 255, 255] } else { [0, 0, 0, 255] });
        }
    }
    let edge = frame(32, 32, PixelLayout::Rgba, vec![pixels]);
    let scene = |blur: f32| Scene {
        tracks: vec![track(vec![Layer { fx: VideoFx { blur, ..Default::default() }, ..media(5) }])],
    };
    let mut frames = Frames(HashMap::from([(MediaId(5), edge)]));

    let Some(sharp) = render_with(&scene(0.0), &mut frames, (32, 32)) else { return };
    assert!(close(sharp.at(13, 16), [1.0; 3]) && close(sharp.at(18, 16), [0.0; 3]));

    let soft = render_with(&scene(8.0), &mut frames, (32, 32)).unwrap();
    let levels: Vec<f32> = [2, 12, 16, 20, 29].map(|x| soft.at(x, 16)[0]).to_vec();
    assert!(levels[0] > 0.97 && levels[4] < 0.03, "{levels:?}");
    assert!((levels[2] - 0.5).abs() < 0.08, "{levels:?}");
    assert!(levels[1] < 0.97 && levels[1] > levels[2] && levels[2] > levels[3] && levels[3] > 0.03, "{levels:?}");
    // The blur is the same in both directions: rows far from any vertical edge are unchanged.
    assert!((soft.at(2, 2)[0] - soft.at(2, 29)[0]).abs() < 0.02);

    // An adjustment event can blur what is below it.
    let fx = VideoFx { blur: 8.0, ..Default::default() };
    let mut adjusted = scene(0.0);
    adjusted.tracks.push(TrackScene {
        level: 1.0,
        adjustments: vec![Adjustment { fx, lut: None, amount: 1.0 }],
        ..Default::default()
    });
    let through = render_with(&adjusted, &mut frames, (32, 32)).unwrap();
    assert!((through.at(16, 16)[0] - 0.5).abs() < 0.08);
}

#[test]
fn a_strong_blur_leaves_nothing_of_fine_details() {
    // Thin columns far apart on the left, a white area on the right.
    let row: Vec<u8> =
        (0..1280).flat_map(|x| if x % 40 < 3 && x < 640 || x >= 960 { [255; 4] } else { [0, 0, 0, 255] }).collect();
    let mut frames = Frames(HashMap::from([(MediaId(1), frame(1280, 16, PixelLayout::Rgba, vec![row.repeat(16)]))]));
    let fx = VideoFx { blur: 60.0, ..Default::default() };
    let scene = Scene { tracks: vec![track(vec![Layer { fx, ..media(1) }])] };
    let Some(picture) = render_with(&scene, &mut frames, (1280, 16)) else { return };
    // The columns make an even grey.
    for x in 200..400 {
        assert!((picture.at(x, 8)[0] - 3.0 / 40.0).abs() < 1.5 / 255.0, "{:?} at {x}", picture.at(x, 8));
    }
    // The edge is a slope as even as that of a Gaussian of 30 pixels.
    let steps = (800..1120).map(|x| picture.at(x + 1, 8)[0] - picture.at(x, 8)[0]);
    let steepest = steps.fold(0.0, f32::max) * 255.0;
    assert!((2.0..5.0).contains(&steepest), "{steepest}");
}

#[test]
fn the_last_frame_stands_in_while_the_next_one_is_decoding() {
    let Some((device, queue)) = device() else { return };
    let mut compositor = Compositor::new(device, queue);
    compositor.resize(16, 16);
    let red = frame(2, 2, PixelLayout::Rgba, vec![[255, 0, 0, 255].repeat(4)]);
    let scene = Scene { tracks: vec![track(vec![media(9)])] };

    compositor.render(&scene, &mut Frames(HashMap::from([(MediaId(9), red)])), 1.0);
    // The source has nothing to give this time.
    compositor.render(&scene, &mut Frames::default(), 1.0);

    let pixels = compositor.read_pixels();
    assert_eq!(&pixels[..4], &[255, 0, 0, 255]);
    // A media never seen is simply not drawn.
    let unknown = Scene { tracks: vec![track(vec![media(10)])] };
    compositor.render(&unknown, &mut Frames::default(), 1.0);
    assert_eq!(&compositor.read_pixels()[..4], &[0, 0, 0, 255]);
}

#[test]
fn titles_are_drawn_over_the_picture() {
    let scene = Scene { tracks: vec![track(vec![solid(TEAL, 1.0)]), track(vec![title("VEGARS", 0.5)])] };
    let Some(picture) = render_with(&scene, &mut Frames::default(), (160, 90)) else { return };

    let white = (0..160)
        .flat_map(|x| (0..90).map(move |y| (x, y)))
        .filter(|(x, y)| close(picture.at(*x, *y), [1.0; 3]))
        .count();
    assert!(white > 100, "only {white} white pixels");
    // Away from the text the track below shows through.
    assert!(close(picture.at(4, 4), TEAL) && close(picture.at(155, 85), TEAL));
}

/// How far apart two pictures are, on average.
fn difference(a: &Picture, b: &Picture) -> f64 {
    let sum: u64 = a.pixels.iter().zip(&b.pixels).map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
    sum as f64 / a.pixels.len() as f64
}

#[test]
fn a_title_larger_than_the_frame_is_whole_once_brought_into_it() {
    // Reduced by half, it looks like one written half as large.
    let text = "GRAND TITRE\nTROP LARGE";
    let style = TextStyle {
        outline_width: 0.05,
        outline_color: [200, 30, 30, 255],
        shadow_offset: [0.1, 0.2],
        shadow_opacity: 0.8,
        ..Default::default()
    };
    let half = Transform2D { scale: [0.5; 2], rotation: 20.0, ..Default::default() };
    let transform = Transform2D { rotation: 20.0, ..Default::default() };
    let mask = Mask {
        shape: MaskShape::Rectangle,
        center: [0.9, 0.6],
        size: [1.2, 0.8],
        rotation: 30.0,
        ..Default::default()
    };
    let half_mask = Mask { center: [0.7, 0.55], size: [0.6, 0.4], feather: mask.feather / 2.0, ..mask };
    let key = ChromaKey { enabled: true, color: [0.8, 0.1, 0.1], ..Default::default() };
    // Blurred a little: they are not made of the same pixels.
    let fx = VideoFx { blur: 4.0, ..Default::default() };
    for (name, fx, half_fx) in [
        ("plain", fx, fx),
        ("masked", VideoFx { mask, ..fx }, VideoFx { mask: half_mask, ..fx }),
        ("keyed", VideoFx { key, ..fx }, VideoFx { key, ..fx }),
    ] {
        let layer = |size: f32, fx: VideoFx, transform: Transform2D| {
            let mut layer = Layer { fx, transform, ..title(text, size) };
            let LayerContent::Text { style: its, .. } = &mut layer.content else { unreachable!() };
            its.clone_from(&style);
            layer
        };
        let (large, small) = (layer(0.5, fx, half), layer(0.25, half_fx, transform));
        let shown = |layer: Layer, sliding: bool| {
            let scene = TransitionScene {
                transition: Transition { kind: TransitionKind::Push, direction: Direction::Left },
                progress: 0.3,
                outgoing: layer.clone(),
                incoming: solid(TEAL, 1.0),
            };
            let over = match sliding {
                true => TrackScene { level: 1.0, transition: Some(scene), ..Default::default() },
                false => track(vec![layer]),
            };
            render_with(
                &Scene { tracks: vec![track(vec![solid(ORANGE, 1.0)]), over] },
                &mut Frames::default(),
                (320, 180),
            )
        };
        for sliding in [false, true] {
            let Some(expected) = shown(small.clone(), sliding) else { return };
            let drawn = shown(large.clone(), sliding).unwrap();
            let apart = difference(&expected, &drawn);
            assert!(apart < 1.3, "{name}, in a transition: {sliding}: {apart}");
        }
    }
}

#[test]
fn titles_are_kept_from_a_picture_to_the_next_however_many() {
    let Some((device, queue)) = device() else { return };
    let mut compositor = Compositor::new(device, queue);
    compositor.resize(64, 36);
    let scene = |count: usize| {
        let titles = (0..count).map(|n| track(vec![title(&n.to_string(), 0.2)]));
        Scene { tracks: titles.collect() }
    };
    compositor.render(&scene(12), &mut Frames::default(), 1.0);
    let drawn = compositor.kept_titles();
    assert_eq!(drawn.len(), 12);
    compositor.render(&scene(12), &mut Frames::default(), 1.0);
    assert_eq!(compositor.kept_titles(), drawn, "none was drawn again");
    // Once they are gone, only the last ones stay.
    compositor.render(&scene(1), &mut Frames::default(), 1.0);
    assert_eq!(compositor.kept_titles().len(), 8);

    // Nor do the large ones pile up: one that a pan/crop brings from 7 frames
    // away takes 7168 by 4032 pixels, that is 116 MB.
    compositor.resize(512, 288);
    let far = |text: &str| {
        let mut layer = title(text, 0.2);
        let LayerContent::Text { position, .. } = &mut layer.content else { unreachable!() };
        *position = [7.2; 2];
        layer.transform.scale = [0.1; 2];
        track(vec![layer])
    };
    for (texts, kept) in [(&["a"][..], 1), (&["b"], 2), (&["c"], 2), (&["a", "b", "c"], 3)] {
        let tracks = texts.iter().map(|text| far(text)).collect();
        compositor.render(&Scene { tracks }, &mut Frames::default(), 1.0);
        assert_eq!(compositor.kept_titles().len(), kept, "{texts:?}");
    }
}

#[test]
fn titles_are_drawn_again_only_when_their_font_comes_back() {
    let Some((device, queue)) = device() else { return };
    let Some(font) = crate::fonts::system_fonts().into_iter().next() else { return };
    let mut compositor = Compositor::new(device, queue);
    compositor.resize(64, 36);
    let path = std::env::temp_dir().join(format!("vegars-font-back-{}.ttf", std::process::id()));
    let titles = [&font.path, &path].map(|path| {
        let mut layer = title("Titre", 0.5);
        let LayerContent::Text { style, .. } = &mut layer.content else { unreachable!() };
        style.font = Some(path.clone());
        track(vec![layer])
    });
    let scene = Scene { tracks: titles.into() };
    let mut kept = || {
        compositor.retry_failed();
        compositor.render(&scene, &mut Frames::default(), 1.0);
        compositor.kept_titles()
    };
    let drawn = kept();
    assert_eq!(drawn.len(), 2);
    assert_eq!(kept(), drawn, "nothing is back");
    std::fs::copy(&font.path, &path).unwrap();
    let again = kept();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(again.len(), 3, "one more, with its font");
    assert_eq!(again[1], drawn[0]);
}

#[test]
fn resizing_reports_when_the_output_texture_changes() {
    let Some((device, queue)) = device() else { return };
    let mut compositor = Compositor::new(device, queue);
    assert!(compositor.resize(64, 36));
    assert!(!compositor.resize(64, 36));
    assert_eq!(compositor.size(), (64, 36));
    assert!(compositor.resize(32, 18));
    assert!(compositor.output_view().is_some());
}

/// Left half `left`, right half `right`, as an RGBA picture of the frame's shape.
fn halves(left: [f32; 3], right: [f32; 3]) -> Arc<VideoFrame> {
    let texel = |[r, g, b]: [f32; 3]| [r, g, b, 1.0].map(|channel| (channel * 255.0).round() as u8);
    let row: Vec<u8> = (0..64).flat_map(|x| texel(if x < 32 { left } else { right })).collect();
    frame(64, 36, PixelLayout::Rgba, vec![row.repeat(36)])
}

const RED: [f32; 3] = [0.8, 0.1, 0.1];
const GREEN: [f32; 3] = [0.1, 0.7, 0.2];
const BLUE: [f32; 3] = [0.1, 0.2, 0.9];
const YELLOW: [f32; 3] = [0.9, 0.8, 0.1];

/// From red | green to blue | yellow.
fn transition(kind: TransitionKind, direction: Direction, progress: f32) -> Option<Picture> {
    let mut frames = Frames::default();
    frames.0.insert(MediaId(1), halves(RED, GREEN));
    frames.0.insert(MediaId(2), halves(BLUE, YELLOW));
    let transition = TransitionScene {
        transition: Transition { kind, direction },
        progress,
        outgoing: media(1),
        incoming: media(2),
    };
    let track = TrackScene { level: 1.0, transition: Some(transition), ..Default::default() };
    render_with(&Scene { tracks: vec![track] }, &mut frames, (64, 36))
}

#[test]
fn every_transition_starts_with_one_picture_and_ends_with_the_other() {
    for kind in TransitionKind::ALL {
        for direction in Direction::ALL {
            for (progress, left, right) in [(0.0, RED, GREEN), (1.0, BLUE, YELLOW)] {
                let Some(picture) = transition(kind, direction, progress) else { return };
                for (x, y) in [(1, 1), (20, 18), (28, 34)] {
                    let case = format!("{kind:?} {direction:?} at {progress}, ({x}, {y})");
                    assert!(close(picture.at(x, y), left), "{case}: {:?}", picture.at(x, y));
                    assert!(close(picture.at(63 - x, y), right), "{case}: {:?}", picture.at(63 - x, y));
                }
            }
        }
    }
}

#[test]
fn a_slide_ends_without_the_first_picture_beside_the_second() {
    let mut frames = Frames::default();
    frames.0.insert(MediaId(1), halves(RED, GREEN));
    // Higher than wide: most of the frame is empty.
    frames.0.insert(MediaId(2), frame(1, 4, PixelLayout::Rgba, vec![[255; 16].to_vec()]));
    let slide = Transition { kind: TransitionKind::Slide, direction: Direction::Left };
    let scene = |progress| {
        let scene = TransitionScene { transition: slide, progress, outgoing: media(1), incoming: media(2) };
        Scene { tracks: vec![TrackScene { level: 1.0, transition: Some(scene), ..Default::default() }] }
    };
    let Some(end) = render_with(&scene(0.999), &mut frames, (64, 36)) else { return };
    assert!(close(end.centre(), [1.0; 3]) && close(end.at(4, 18), [0.0; 3]), "{:?}", end.at(4, 18));
    // Half-way, it covers the half of the frame it is on.
    let half = render_with(&scene(0.5), &mut frames, (64, 36)).unwrap();
    assert!(close(half.at(4, 18), RED) && close(half.at(36, 18), [0.0; 3]));
}

#[test]
fn transitions_go_through_what_their_name_says() {
    use Direction::{Down, Left, Right};
    let Some(black) = transition(TransitionKind::DipToBlack, Left, 0.5) else { return };
    let at = |kind, direction, progress, x, y| transition(kind, direction, progress).unwrap().at(x, y);
    assert!(close(black.centre(), [0.0; 3]));
    assert!(close(at(TransitionKind::DipToWhite, Left, 0.5, 10, 10), [1.0; 3]));
    assert!(close(at(TransitionKind::DipToBlack, Left, 0.25, 10, 10), RED.map(|channel| channel / 2.0)));
    assert!(close(at(TransitionKind::Flash, Left, 0.5, 10, 10), [1.0; 3]));

    // A wipe to the right uncovers the left first; downwards, the top.
    assert!(close(at(TransitionKind::Wipe, Right, 0.25, 4, 18), BLUE));
    assert!(close(at(TransitionKind::Wipe, Right, 0.25, 40, 18), GREEN));
    assert!(close(at(TransitionKind::Wipe, Down, 0.5, 4, 4), BLUE));
    assert!(close(at(TransitionKind::Wipe, Down, 0.5, 4, 32), RED));

    // Pushed to the left by half a frame: the right half of one picture, then
    // the left half of the other.
    assert!(close(at(TransitionKind::Push, Left, 0.5, 10, 18), GREEN));
    assert!(close(at(TransitionKind::Push, Left, 0.5, 50, 18), BLUE));
    // Slid over, the first picture does not move.
    assert!(close(at(TransitionKind::Slide, Left, 0.5, 10, 18), RED));
    assert!(close(at(TransitionKind::Slide, Left, 0.5, 50, 18), BLUE));

    // The zoom keeps the vertical edge in the middle, and mixes both pictures.
    let zoom = at(TransitionKind::Zoom, Left, 0.5, 26, 18);
    assert!(close(zoom, [0, 1, 2].map(|i| (RED[i] + BLUE[i]) / 2.0)), "{zoom:?}");
    // Swinging, everything is blurred together.
    let whip = transition(TransitionKind::WhipPan, Left, 0.5).unwrap();
    let steps = (1..64).map(|x| {
        let (a, b) = (whip.at(x - 1, 18), whip.at(x, 18));
        (0..3).map(|i| (a[i] - b[i]).abs()).fold(0.0, f32::max)
    });
    assert!(steps.fold(0.0, f32::max) < 0.12, "no sharp edge is left");
}

#[test]
fn blend_modes_match_the_cpu_reference() {
    for blend in BlendMode::ALL {
        for (below, above) in [(ORANGE, TEAL), (TEAL, ORANGE), ([0.9, 0.5, 0.0], [0.7, 0.2, 1.0])] {
            for level in [1.0, 0.4] {
                let upper = TrackScene { level, blend, ..track(vec![solid(above, 1.0)]) };
                let scene = Scene { tracks: vec![track(vec![solid(below, 1.0)]), upper] };
                let Some(picture) = render(&scene) else { return };
                let blended = blend.blend(below, above);
                let expected = [0, 1, 2].map(|i| below[i] + (blended[i] - below[i]) * level);
                assert!(close(picture.centre(), expected), "{blend:?} at {level}: {:?}", picture.centre());
            }
        }
    }
    // Over nothing, a track shows as it is, whatever its mode.
    let alone = TrackScene { blend: BlendMode::Multiply, ..track(vec![solid(ORANGE, 1.0)]) };
    assert!(close(render(&Scene { tracks: vec![alone] }).unwrap().centre(), ORANGE));
}

#[test]
fn a_fade_under_an_adjustment_stays_dark_under_the_blend_modes() {
    // The end of a fade out, with the blacks lifted, everywhere or in a mask.
    let wheels = Wheels { lift: [0.1; 3], ..Default::default() };
    for shape in [MaskShape::None, MaskShape::Ellipse] {
        let fx = VideoFx { wheels, mask: Mask { shape, ..Default::default() }, ..Default::default() };
        let adjustments = vec![Adjustment { fx, lut: None, amount: 1.0 }];
        let adjusted = TrackScene { level: 1.0, adjustments, ..Default::default() };
        let mut tracks = vec![track(vec![solid(ORANGE, 0.1)]), adjusted];
        let Some(expected) = render(&Scene { tracks: tracks.clone() }) else { return };
        // White multiplied and black added change nothing.
        for (blend, color) in
            [(BlendMode::Multiply, [1.0; 3]), (BlendMode::Add, [0.0; 3]), (BlendMode::Screen, [0.0; 3])]
        {
            tracks.truncate(2);
            tracks.push(TrackScene { blend, ..track(vec![solid(color, 1.0)]) });
            let picture = render(&Scene { tracks: tracks.clone() }).unwrap();
            assert!(close(picture.centre(), expected.centre()), "{blend:?}, {shape:?}: {:?}", picture.centre());
        }
    }
}

#[test]
fn a_turned_media_is_drawn_upright_and_in_its_shape() {
    // Red on the left of the file, green on the right, twice as wide as high.
    let row = (0..16).flat_map(|x| if x < 8 { [255, 0, 0, 255] } else { [0, 255, 0, 255] });
    let pixels: Vec<u8> = std::iter::repeat_n(row.collect::<Vec<u8>>(), 8).flatten().collect();
    let mut frames = Frames(HashMap::from([(MediaId(1), frame(16, 8, PixelLayout::Rgba, vec![pixels]))]));
    // Where the red goes: to the left, the top, the right, then the bottom.
    let places = [((8, 32), (32, 8)), ((32, 8), (8, 32)), ((56, 32), (32, 8)), ((32, 56), (8, 32))];
    for (quarter_turns, (red, bar)) in places.into_iter().enumerate() {
        let mut layer = media(1);
        let LayerContent::Media { turns, .. } = &mut layer.content else { unreachable!() };
        *turns = quarter_turns as u8;
        let scene = Scene { tracks: vec![track(vec![layer])] };
        let Some(picture) = render_with(&scene, &mut frames, (64, 64)) else { return };
        assert!(close(picture.at(red.0, red.1), [1.0, 0.0, 0.0]), "{quarter_turns} turns");
        assert!(close(picture.at(bar.0, bar.1), [0.0; 3]), "{quarter_turns} turns: beside the picture");
    }
}

#[test]
fn pixels_that_are_not_square_are_drawn_in_their_shape() {
    // Square in the file, but its pixels are twice as wide as high.
    let mut frames = Frames(HashMap::from([(MediaId(1), frame(8, 8, PixelLayout::Rgba, vec![[255; 4].repeat(64)]))]));
    for (quarter_turns, (inside, bar)) in [(0, ((8, 32), (32, 8))), (1, ((32, 8), (8, 32)))] {
        let mut layer = media(1);
        let LayerContent::Media { turns, pixel_aspect, .. } = &mut layer.content else { unreachable!() };
        (*turns, *pixel_aspect) = (quarter_turns, 2.0);
        let scene = Scene { tracks: vec![track(vec![layer])] };
        let Some(picture) = render_with(&scene, &mut frames, (64, 64)) else { return };
        assert!(close(picture.at(inside.0, inside.1), [1.0; 3]), "{quarter_turns} turns");
        assert!(close(picture.at(bar.0, bar.1), [0.0; 3]), "{quarter_turns} turns: beside the picture");
    }
}

#[test]
fn the_picture_of_another_file_does_not_stand_in() {
    let Some((device, queue)) = device() else { return };
    let mut compositor = Compositor::new(device, queue);
    compositor.resize(64, 36);
    let scene = Scene { tracks: vec![track(vec![media(1)])] };
    let source = |path: &str| {
        let duration = Time::from_secs(1);
        Arc::new(MediaSource {
            id: MediaId(1),
            path: path.into(),
            name: "a".into(),
            duration,
            video: None,
            audio: vec![],
        })
    };
    let red = frame(2, 2, PixelLayout::Rgba, vec![[255, 0, 0, 255].repeat(4)]);
    let mut shown = |file: &Arc<MediaSource>, frames: &[(MediaId, Arc<VideoFrame>)]| {
        compositor.follow_media(std::slice::from_ref(file));
        compositor.render(&scene, &mut Frames(frames.iter().cloned().collect()), 1.0);
        let pixels = compositor.read_pixels();
        Picture { size: (64, 36), pixels }.centre()
    };
    let first = source("a/plan.mp4");
    assert!(close(shown(&first, &[(MediaId(1), red)]), [1.0, 0.0, 0.0]));
    // The next frame is late: the last one stays, even if the media was edited.
    assert!(close(shown(&first, &[]), [1.0, 0.0, 0.0]));
    assert!(close(shown(&source("a/plan.mp4"), &[]), [1.0, 0.0, 0.0]));
    // Another project gives the same number to another file.
    assert!(close(shown(&source("b/plan.mp4"), &[]), [0.0; 3]));
    assert!(close(shown(&first, &[]), [0.0; 3]), "it is gone for good");
}

#[test]
fn memory_does_not_grow_with_the_number_of_media() {
    let Some((device, queue)) = device() else { return };
    let mut compositor = Compositor::new(device, queue);
    compositor.resize(16, 16);
    // Photos of 64 MB each.
    let photos: Vec<_> =
        (0..12).map(|_| frame(4096, 4096, PixelLayout::Rgba, vec![vec![0; 4096 * 4096 * 4]])).collect();
    for (index, photo) in photos.iter().enumerate() {
        let mut frames = Frames(HashMap::from([(MediaId(index as u64), Arc::clone(photo))]));
        compositor.render(&Scene { tracks: vec![track(vec![media(index as u64)])] }, &mut frames, 1.0);
    }
    let kept = photos.iter().filter(|photo| Arc::strong_count(photo) > 1).count();
    assert!((1..=8).contains(&kept), "{kept} photos kept");
}

#[test]
fn every_photo_on_screen_stays_there_while_waiting() {
    let Some((device, queue)) = device() else { return };
    let mut compositor = Compositor::new(device, queue);
    compositor.resize(16, 16);
    // Six photos of 64 MB together, more than is kept of those gone by.
    let photo = |id: u64| (MediaId(id), frame(4096, 4096, PixelLayout::Rgba, vec![vec![200; 4096 * 4096 * 4]]));
    let photos: HashMap<_, _> = (0..6).map(photo).collect();
    let scene = Scene { tracks: (0..6).map(|id| track(vec![media(id)])).collect() };
    compositor.render(&scene, &mut Frames(photos.clone()), 1.0);
    // None is ready for the next pictures: each still has its last one.
    for _ in 0..3 {
        compositor.render(&scene, &mut Frames::default(), 1.0);
        // Here, with its texture, and as the last frame of its media.
        assert!(photos.values().all(|photo| Arc::strong_count(photo) == 3));
    }
    compositor.render(&Scene::default(), &mut Frames::default(), 1.0);
    assert_eq!(photos.values().filter(|photo| Arc::strong_count(photo) == 3).count(), 4);
}
