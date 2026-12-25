use super::*;
use crate::render::{
    fixed::{FixedMaterial, FixedMaterial3d, Lighting, Surface},
    fixed_pass::probe_updates,
    rt::{self, HardwareRtEnabled},
    scene::{GameMesh, PlayerBallMesh, PushBoxMesh, StaticGameMesh},
};
use bevy::render::storage::ShaderBuffer;

fn slab(app: &mut App, center: Vec3, size: Vec3, color: Vec3) -> Entity {
    let mesh = app
        .world_mut()
        .resource_mut::<Assets<Mesh>>()
        .add(Cuboid::from_size(size));
    let material = app
        .world_mut()
        .resource_mut::<Assets<FixedMaterial>>()
        .add(FixedMaterial {
            surface: Surface {
                diffuse: color.extend(1.),
                settings: Vec4::new(0., 0., -1., 2.),
                ..default()
            },
            ..default()
        });
    app.world_mut()
        .spawn((
            GameMesh,
            Mesh3d(mesh),
            FixedMaterial3d(material),
            Transform::from_translation(center),
        ))
        .id()
}

fn floor_scene() -> (App, Handle<Image>, Lighting) {
    let mut app = offscreen_app();
    app.add_plugins(GamePass);
    app.finish();
    app.cleanup();
    assert!(rt::is_active(), "requires hardware ray queries");
    app.insert_resource(HardwareRtEnabled(true));
    let image = app
        .world_mut()
        .resource_mut::<Assets<Image>>()
        .add(Image::new_target_texture(
            128,
            128,
            wgpu::TextureFormat::Rgba8UnormSrgb,
            None,
        ));
    app.world_mut().spawn((
        Camera3d::default(),
        RenderTarget::Image(image.clone().into()),
        Msaa::Off,
        bevy::core_pipeline::tonemapping::Tonemapping::None,
        Transform::from_xyz(0., 10., 0.).looking_at(Vec3::ZERO, Vec3::NEG_Z),
    ));
    let mut light = Lighting::default();
    light.counts = UVec4::new(1, 1, 1, 0);
    light.lamps[0].color = Vec4::new(1., 1., 1., 0.);
    light.lamps[0].direction = Vec3::new(1., -0.35, 0.).normalize().extend(3.);
    slab(
        &mut app,
        Vec3::new(0., -0.1, 0.),
        Vec3::new(40., 0.2, 40.),
        Vec3::ONE,
    );
    (app, image, light)
}

fn capture_floor(app: &mut App, image: &Handle<Image>) -> Vec<u8> {
    for _ in 0..12 {
        app.update();
        wait_for_gpu(app);
    }
    screenshot(app, image)
}

fn pixel(pixels: &[u8], x: usize, y: usize) -> Vec3 {
    let i = (128 * y + x) * 4;
    Vec3::new(pixels[i] as f32, pixels[i + 1] as f32, pixels[i + 2] as f32)
}

fn center(pixels: &[u8]) -> Vec3 {
    let mut sum = Vec3::ZERO;
    for y in 56..72 {
        for x in 56..72 {
            sum += pixel(pixels, x, y);
        }
    }
    sum / 256.
}

#[test]
#[ignore = "requires hardware ray queries"]
fn sun_bounds_match_full_tracing_for_a_moving_thin_shadow() {
    let (mut app, image, mut lighting) = floor_scene();
    lighting.lamps[0].direction = Vec3::new(1., -1., 0.35).normalize().extend(3.);
    fixed::update_lighting(
        lighting,
        &mut app.world_mut().resource_mut::<Assets<ShaderBuffer>>(),
        &mut None,
    );
    let world = app.world_mut();
    world
        .query_filtered::<&mut Transform, With<Camera3d>>()
        .single_mut(world)
        .unwrap()
        .translation = Vec3::Y * 36.;
    let strip = slab(&mut app, Vec3::ZERO, Vec3::new(0.7, 0.08, 12.), Vec3::ZERO);
    let mut previous = None;
    for x in [-8., -7.87, -7.21] {
        *app.world_mut().get_mut::<Transform>(strip).unwrap() = Transform::from_xyz(x, 8., -2.8)
            .with_rotation(Quat::from_rotation_y(0.4) * Quat::from_rotation_x(0.2))
            .with_scale(Vec3::new(0.8, 1., 1.2));
        let filtered = capture_floor(&mut app, &image);
        if let Some(last) = previous {
            assert!(filtered != last, "the shadow did not move");
        }
        // Force full tracing via the precision guard. This object cannot
        // intersect any of the camera, shadow or diffuse rays in the view.
        let far = slab(&mut app, Vec3::X * 10000., Vec3::ONE, Vec3::ZERO);
        let reference = capture_floor(&mut app, &image);
        assert!(filtered == reference, "shadow changed at x={x}");
        app.world_mut().despawn(far);
        previous = Some(filtered);
    }
}

#[test]
#[ignore = "requires hardware ray queries"]
fn player_crossing_a_probe_keeps_sky_fill_and_casts_a_direct_shadow() {
    let (mut app, image, mut lighting) = floor_scene();
    lighting.sky_color = Vec4::new(0.5, 0.5, 0.5, 0.);
    lighting.lamps[0].direction = Vec3::new(1., -1., -1.).normalize().extend(3.);
    lighting.lamps[0].color = Vec4::ZERO;
    let render = |app: &mut App, light| {
        fixed::update_lighting(
            light,
            &mut app.world_mut().resource_mut::<Assets<ShaderBuffer>>(),
            &mut None,
        );
        capture_floor(app, &image)
    };
    // The test cube encloses one of the four nearest sky probes. Keep the
    // sphere radius at zero initially to isolate the instance mask.
    let sky = center(&render(&mut app, lighting));
    let cube = slab(
        &mut app,
        Vec3::new(-1.6, 1.6, 1.6),
        Vec3::splat(1.6),
        Vec3::ZERO,
    );
    let blocked = center(&render(&mut app, lighting));
    assert!(blocked.x < sky.x - 6., "{blocked:?} {sky:?}");
    app.world_mut().entity_mut(cube).insert(PlayerBallMesh);
    let restored = center(&render(&mut app, lighting));
    assert!(restored.abs_diff_eq(sky, 1.), "{restored:?} {sky:?}");
    lighting.lamps[0].color = Vec4::new(1., 1., 1., 0.);
    let shadow = center(&render(&mut app, lighting));
    assert!(shadow.abs_diff_eq(restored, 1.), "{shadow:?} {restored:?}");
    app.world_mut().despawn(cube);
    let lit = center(&render(&mut app, lighting));
    assert!(lit.x > shadow.x + 80., "{lit:?} {shadow:?}");

    // A small vertical motion across contact must not switch AO off.
    lighting.lamps[0].color = Vec4::ZERO;
    let mut last = 0.;
    for height in [1.99, 2.01, 2.10, 2.14] {
        lighting.ball_sphere = Vec4::new(0., height, 0., 2.);
        let value = pixel(&render(&mut app, lighting), 64, 64).x;
        assert!(value < sky.x - 20.);
        if last > 0. {
            assert!((value - last).abs() < 9., "{last} {value}");
        }
        last = value;
    }
}

#[test]
#[ignore = "requires hardware ray queries"]
fn pushing_a_box_through_a_probe_keeps_contact_and_direct_shadows() {
    let (mut app, image, mut lighting) = floor_scene();
    lighting.sky_color = Vec4::new(0.7, 0.7, 0.7, 0.);
    lighting.lamps[0].direction = Vec3::new(1., -0.6, -0.57).normalize().extend(3.);
    let set_light = |app: &mut App, light| {
        fixed::update_lighting(
            light,
            &mut app.world_mut().resource_mut::<Assets<ShaderBuffer>>(),
            &mut None,
        );
    };
    let sun = lighting.lamps[0].color;
    lighting.lamps[0].color = Vec4::ZERO;
    set_light(&mut app, lighting);
    let sky = capture_floor(&mut app, &image);
    let entity = slab(&mut app, Vec3::ZERO, Vec3::splat(2.4), Vec3::ZERO);
    app.world_mut().entity_mut(entity).insert(PushBoxMesh);

    // At x = -2.8 the right face moves through the probe at (-1.6, 1.6, 1.6).
    // Sample a fixed patch of floor that stays outside the box at all times.
    let mut previous = None::<f32>;
    for x in [-2.9, -2.83, -2.8, -2.77, -2.7] {
        app.world_mut()
            .get_mut::<Transform>(entity)
            .unwrap()
            .translation = Vec3::new(x, 1.2, 1.6);
        let value = pixel(&capture_floor(&mut app, &image), 52, 74).x;
        if let Some(last) = previous {
            assert!((value - last).abs() <= 2., "x={x}: {last} -> {value}");
        }
        previous = Some(value);
    }
    app.world_mut()
        .get_mut::<Transform>(entity)
        .unwrap()
        .translation
        .x = -2.08;
    let near = capture_floor(&mut app, &image);
    let contact = pixel(&near, 52, 74).x;
    assert!(
        contact < previous.unwrap() - 3.,
        "contact={contact} previous={previous:?}"
    );
    lighting.lamps[0].color = sun;
    set_light(&mut app, lighting);
    let shadow = center(&capture_floor(&mut app, &image));
    assert!(
        shadow.abs_diff_eq(center(&near), 1.),
        "{shadow:?} {:?}",
        center(&near)
    );
    app.world_mut().despawn(entity);
    let lit = center(&capture_floor(&mut app, &image));
    assert!(lit.x > shadow.x + 50., "{lit:?} {shadow:?}");
    lighting.lamps[0].color = Vec4::ZERO;
    set_light(&mut app, lighting);
    assert_eq!(
        pixel(&capture_floor(&mut app, &image), 52, 74),
        pixel(&sky, 52, 74)
    );
}

#[test]
#[ignore = "requires hardware ray queries"]
fn black_border_of_a_reward_glow_adds_no_light() {
    let (mut app, image, mut lighting) = floor_scene();
    lighting.lamps[0].direction = Vec3::NEG_Y.extend(3.);
    lighting.lamps[0].color = Vec4::splat(0.4);
    fixed::update_lighting(
        lighting,
        &mut app.world_mut().resource_mut::<Assets<ShaderBuffer>>(),
        &mut None,
    );
    let floor = capture_floor(&mut app, &image);
    let glow = slab(
        &mut app,
        Vec3::Y * 0.05,
        Vec3::new(6., 0.02, 6.),
        Vec3::ZERO,
    );
    let handle = app.world().get::<FixedMaterial3d>(glow).unwrap().0.clone();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let pack = ResourcePack::load_native_level(&root, 1).unwrap();
    let source = pack.resource("P_Extra_Point").unwrap();
    let id = source
        .objects
        .iter()
        .position(|o| o.name == b"ShadowPolyBig")
        .unwrap();
    let authored = source.material(id as u32).unwrap();
    let mut material = FixedMaterial::authored(authored, false);
    material.texture = SceneView::new(&root).unwrap().image(
        &source,
        authored.texture.unwrap(),
        &mut app.world_mut().resource_mut::<Assets<Image>>(),
        bevy::image::ImageAddressMode::Repeat,
    );
    assert!(material.texture.is_some());
    *app.world_mut()
        .resource_mut::<Assets<FixedMaterial>>()
        .get_mut(&handle)
        .unwrap() = material;
    let result = capture_floor(&mut app, &image);
    assert!(center(&result).x > center(&floor).x + 5.);
    for (x, y) in [(25, 25), (102, 25), (25, 102), (102, 102)] {
        let corner = pixel(&result, x, y);
        assert!(corner.abs_diff_eq(pixel(&floor, x, y), 1.), "{corner:?}");
    }
}

// The camera sees only a white floor. A white directional lamp shines
// across it onto a wall outside the frustum, with no coloured lights.
#[test]
#[ignore = "requires hardware ray queries"]
fn diffuse_color_bleeds_from_an_offscreen_wall_and_stops_at_a_blocker() {
    let (mut app, image, mut light) = floor_scene();
    fixed::update_lighting(
        light,
        &mut app.world_mut().resource_mut::<Assets<ShaderBuffer>>(),
        &mut None,
    );
    let sample = |app: &mut App| center(&capture_floor(app, &image));
    let floor = sample(&mut app);
    assert!(
        floor.x > 40. && floor.x < 225. && (floor.x - floor.y).abs() < 1.,
        "{floor:?}"
    );
    let size = Vec3::new(0.1, 18., 40.);
    let wall = slab(&mut app, Vec3::new(6., 8., 0.), size, Vec3::X);
    app.world_mut().entity_mut(wall).insert(StaticGameMesh);
    let red = sample(&mut app);
    let handle = app.world().get::<FixedMaterial3d>(wall).unwrap().0.clone();
    app.world_mut()
        .resource_mut::<Assets<FixedMaterial>>()
        .get_mut(&handle)
        .unwrap()
        .surface
        .diffuse = Vec3::Y.extend(1.);
    let green = sample(&mut app);
    let blocker = slab(&mut app, Vec3::new(3.5, 8., 0.), size, Vec3::ZERO);
    let blocked = sample(&mut app);
    app.world_mut().despawn(blocker);
    let restored = sample(&mut app);
    println!(
        "floor={floor:?} red={red:?} green={green:?} blocked={blocked:?} restored={restored:?}"
    );
    assert!(red.x > floor.x + 5. && (red.y - floor.y).abs() < 1.);
    assert!(green.y > floor.y + 5. && (green.x - floor.x).abs() < 1.);
    assert!(blocked.abs_diff_eq(floor, 1.));
    assert_eq!(restored, green);

    let updates = probe_updates(&app).unwrap();
    assert_eq!(sample(&mut app), green);
    assert_eq!(probe_updates(&app), Some(updates));

    // Neither the light buffer handle nor the geometry changes here.
    light.lamps[0].color.y = 0.;
    fixed::update_lighting(
        light,
        &mut app.world_mut().resource_mut::<Assets<ShaderBuffer>>(),
        &mut None,
    );
    let relit = sample(&mut app);
    assert!(relit.y < 8. && (relit.x - floor.x).abs() < 1., "{relit:?}");
    assert!(probe_updates(&app).unwrap() > updates);

    app.insert_resource(HardwareRtEnabled(false));
    let fallback = sample(&mut app);
    assert!(fallback.abs_diff_eq(relit, 1.), "{fallback:?}");
    assert_eq!(probe_updates(&app), None);
    app.insert_resource(HardwareRtEnabled(true));
    assert_eq!(sample(&mut app), relit);

    // With all three linear channels above one, clipping the lighting
    // before compositing used to return solid white. The shoulder should
    // retain the colour ratios as well as a little highlight headroom.
    app.world_mut().despawn(wall);
    light.lamps[0].color = Vec4::new(4., 8., 12., 0.);
    fixed::update_lighting(
        light,
        &mut app.world_mut().resource_mut::<Assets<ShaderBuffer>>(),
        &mut None,
    );
    let bright = sample(&mut app);
    println!("bright={bright:?}");
    assert!(bright.x + 30. < bright.y && bright.y + 20. < bright.z && bright.z < 255.);
}

#[test]
#[ignore = "requires hardware ray queries"]
fn sky_fill_is_independent_of_ball_position_but_a_roof_occludes_it() {
    let (mut app, image, mut light) = floor_scene();
    light.lamps[0].direction = Vec3::new(1., -1., 0.).normalize().extend(3.);
    light.sky_color = Vec4::new(0.30, 0.45, 0.65, 0.);
    // This thin strip is outside the camera and shadows the centre.
    // It leaves most of the sky visible on either side.
    slab(
        &mut app,
        Vec3::new(-8., 8., 0.),
        Vec3::new(2.4, 0.2, 60.),
        Vec3::ZERO,
    );
    let render = |app: &mut App, position: Vec3| {
        let mut lighting = light;
        // Isolate player position from its geometry and local occlusion.
        lighting.ball_sphere = position.extend(0.);
        fixed::update_lighting(
            lighting,
            &mut app.world_mut().resource_mut::<Assets<ShaderBuffer>>(),
            &mut None,
        );
        capture_floor(app, &image)
    };
    let first = render(&mut app, Vec3::ZERO);
    let shadow = center(&first);
    let lit = pixel(&first, 8, 64);
    let penumbra = (0..128)
        .filter(|&x| {
            let g = pixel(&first, x, 64).y;
            g > shadow.y + 12. && g < lit.y - 12.
        })
        .count();
    println!("open shadow={shadow:?} lit={lit:?} partial pixels={penumbra}");
    assert!(shadow.z > shadow.x + 15. && shadow.x > 45.);
    assert!(lit.y > shadow.y + 80. && penumbra >= 4);
    // Include the heights above the HS01 floor during the spiral-rail
    // jump and both former distance transitions.
    for position in [
        Vec3::Y * 6.52,
        Vec3::Y * 13.49,
        Vec3::Y * 17.,
        Vec3::X * 25.,
        Vec3::Z * 30.,
        Vec3::X * 37.,
        Vec3::Y * 60.,
    ] {
        assert!(render(&mut app, position) == first, "position={position:?}");
    }
    assert_eq!(render(&mut app, Vec3::ZERO), first);
    // A black ceiling above the camera should remove the blue fill.
    slab(
        &mut app,
        Vec3::new(0., 12., 0.),
        Vec3::new(80., 0.2, 80.),
        Vec3::ZERO,
    );
    let covered = center(&render(&mut app, Vec3::ZERO));
    println!("covered={covered:?}");
    assert!(covered.z < shadow.z * 0.5);
}

#[test]
#[ignore = "requires hardware ray queries"]
fn shadow_between_walls_keeps_its_fill_across_distance_and_camera_cuts() {
    let (mut app, image, mut light) = floor_scene();
    light.lamps[0].direction = Vec3::new(1., -1., 0.).normalize().extend(3.);
    light.sky_color = Vec4::new(0.30, 0.45, 0.65, 0.);
    // The strip casts a shadow across an open channel. Like the wall at
    // HS01 input 11500, these walls enclosed the old coarse sky probes.
    slab(
        &mut app,
        Vec3::new(-8., 8., 0.),
        Vec3::new(2.4, 0.2, 60.),
        Vec3::ZERO,
    );
    for z in [-4.8, 4.8] {
        slab(
            &mut app,
            Vec3::new(0., 4., z),
            Vec3::new(30., 8., 1.4),
            Vec3::ZERO,
        );
    }
    let render = |app: &mut App, x| {
        let mut lighting = light;
        // The entire floor in view is outside the player's local AO.
        lighting.ball_sphere = Vec4::new(x, 2., 0., 2.);
        fixed::update_lighting(
            lighting,
            &mut app.world_mut().resource_mut::<Assets<ShaderBuffer>>(),
            &mut None,
        );
        capture_floor(app, &image)
    };
    let first = render(&mut app, 20.);
    let shadow = pixel(&first, 64, 64);
    assert!(shadow.z > 45. && shadow.z > shadow.x + 10., "{shadow:?}");
    for x in [23., 25., 27., 30., 38., 45., 60.] {
        let frame = render(&mut app, x);
        assert!(
            frame == first,
            "ball x={x}, {:?} vs {shadow:?}",
            pixel(&frame, 64, 64)
        );
    }

    // Remap the atlas, look away entirely, then return to the same scene.
    let move_camera = |app: &mut App, eye| {
        let world = app.world_mut();
        world
            .query_filtered::<&mut Transform, With<Camera3d>>()
            .single_mut(world)
            .unwrap()
            .translation = eye;
        capture_floor(app, &image)
    };
    for height in [32., 64., 100.] {
        let far = pixel(&move_camera(&mut app, Vec3::Y * height), 64, 64);
        assert!(
            far.abs_diff_eq(shadow, 5.),
            "height={height}, {far:?} vs {shadow:?}"
        );
    }
    let _ = move_camera(&mut app, Vec3::new(200., 10., 0.));
    assert!(move_camera(&mut app, Vec3::Y * 10.) == first);
}
